//! Incremental owner backups (D7): a backup stored as a delta against a full
//! base backup, and the composition that turns the two back into the exact
//! snapshot bytes.
//!
//! A delta file starts with [`DELTA_MAGIC`] (never the first bytes of a JSON
//! snapshot), a little-endian `u32` header length and a JSON [`DeltaHeader`]
//! naming its base file (in the same directory), the base's size and SHA-256,
//! and the composed snapshot's size and SHA-256. A zstd stream of operations
//! follows:
//!
//! - `COPY n`: the next `n` bytes of the base are the next `n` bytes of the
//!   snapshot;
//! - `SKIP n`: the next `n` bytes of the base are not in the snapshot;
//! - `LIT n` and `n` bytes: bytes of the snapshot that are not in the base;
//! - `END`.
//!
//! The base is read front to back, never backwards, so composing streams:
//! its memory is a few buffers, whatever the snapshot's size.
//!
//! The encoder walks the base and the new snapshot as two JSON token streams
//! in lockstep (objects key by key, arrays element by element). A `COPY` is
//! emitted only for bytes it compared equal, at the base offset it read them
//! from (checked on every copy), so the composition reproduces the new
//! snapshot byte for byte whatever the input is: JSON structure only decides
//! how much is copied. Anything it does not expect (a token too long, too
//! deep a nesting, bytes that are not JSON) turns the rest of the new
//! snapshot into literal bytes, never into an error.

use serde::{Deserialize, Serialize};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// First bytes of a delta file.
pub const DELTA_MAGIC: [u8; 8] = *b"AARNNDL1";
/// Format version in [`DeltaHeader::version`].
pub const DELTA_VERSION: u32 = 1;
/// Extension of a delta file (a full backup is `.snapshot.json`).
pub const DELTA_EXTENSION: &str = ".snapshot.delta";
/// Largest header a reader accepts.
const MAX_HEADER_BYTES: u32 = 64 * 1024;
/// Longest single token (a string or a scalar) the encoder compares; a
/// longer one makes the rest of the snapshot literal.
const MAX_TOKEN_BYTES: usize = 16 * 1024 * 1024;
/// Deepest nesting the encoder follows; deeper makes the rest literal.
const MAX_DEPTH: usize = 256;
/// Members the encoder looks ahead in a base object for the key the new
/// snapshot has next, and the bytes one look-ahead reads: members absent
/// from the new snapshot are skipped in the base; otherwise the key is new.
const LOOKAHEAD_MEMBERS: usize = 64;
const LOOKAHEAD_BYTES: u64 = 16 * 1024 * 1024;
/// Literal bytes buffered before they are written as one operation.
const LITERAL_FLUSH_BYTES: usize = 64 * 1024;

/// Shared tokens at most this long inside a run of literals are written as
/// literals too ([`OpWriter::copy_short`]).
const SHORT_COPY_BYTES: usize = 8;
/// zstd level of the operation stream.
const ZSTD_LEVEL: i32 = 3;
const READ_BUFFER_BYTES: usize = 1 << 20;
/// The window each token stream reads its input through (it starts small
/// and grows to this as the input does).
const WINDOW_BYTES: usize = 4 << 20;
const FIRST_WINDOW_BYTES: usize = 64 << 10;

const OP_END: u8 = 0;
const OP_COPY: u8 = 1;
const OP_SKIP: u8 = 2;
const OP_LIT: u8 = 3;

/// What a delta file says about itself and its base.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaHeader {
    pub version: u32,
    /// The base file's name, in the delta's directory.
    pub base_file: String,
    pub base_bytes: u64,
    /// SHA-256 of the base, lower-case hex (as its catalog entry records).
    pub base_sha256: String,
    /// Length of the composed snapshot.
    pub bytes: u64,
    /// SHA-256 of the composed snapshot, lower-case hex.
    pub sha256: String,
}

/// What encoding a delta did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeltaStats {
    /// Bytes of the new snapshot copied from the base.
    pub copied: u64,
    /// Bytes of the new snapshot stored literally.
    pub literal: u64,
    /// Bytes of the base skipped.
    pub skipped: u64,
    /// Operations written.
    pub ops: u64,
    /// Size of the delta file (header and compressed operations).
    pub file_bytes: u64,
}

fn write_varint(out: &mut impl Write, mut value: u64) -> io::Result<()> {
    let mut bytes = [0u8; 10];
    let mut len = 0;
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            bytes[len] = byte;
            len += 1;
            break;
        }
        bytes[len] = byte | 0x80;
        len += 1;
    }
    out.write_all(&bytes[..len])
}

fn read_varint(input: &mut impl Read) -> io::Result<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let mut byte = [0u8; 1];
        input.read_exact(&mut byte)?;
        value |= u64::from(byte[0] & 0x7f) << shift;
        if byte[0] & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(invalid("a delta operation length is too long"))
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Writes the operations, merging runs of one kind, and keeps the base
/// offset the composition will be at.
struct OpWriter<W: Write> {
    out: W,
    copy: u64,
    skip: u64,
    literal: Vec<u8>,
    /// Base bytes copied or skipped so far: where a composition reads next.
    base_cursor: u64,
    stats: DeltaStats,
}

impl<W: Write> OpWriter<W> {
    fn new(out: W) -> Self {
        Self {
            out,
            copy: 0,
            skip: 0,
            literal: Vec::new(),
            base_cursor: 0,
            stats: DeltaStats::default(),
        }
    }

    fn flush_copy(&mut self) -> io::Result<()> {
        if self.copy > 0 {
            self.out.write_all(&[OP_COPY])?;
            write_varint(&mut self.out, self.copy)?;
            self.stats.ops += 1;
            self.copy = 0;
        }
        Ok(())
    }

    fn flush_skip(&mut self) -> io::Result<()> {
        if self.skip > 0 {
            self.out.write_all(&[OP_SKIP])?;
            write_varint(&mut self.out, self.skip)?;
            self.stats.ops += 1;
            self.skip = 0;
        }
        Ok(())
    }

    fn flush_literal(&mut self) -> io::Result<()> {
        if !self.literal.is_empty() {
            self.out.write_all(&[OP_LIT])?;
            write_varint(&mut self.out, self.literal.len() as u64)?;
            self.out.write_all(&self.literal)?;
            self.stats.ops += 1;
            self.literal.clear();
        }
        Ok(())
    }

    /// Copy the `n` base bytes at offset `at`, skipping the base bytes
    /// before it the walk passed over. A copy never goes back: the one
    /// invariant the composition's correctness rests on.
    fn copy(&mut self, at: u64, n: u64) -> io::Result<()> {
        if n == 0 {
            return Ok(());
        }
        if at < self.base_cursor {
            return Err(io::Error::other(format!(
                "delta encoder out of step: a copy at base offset {at}, the composition at {}",
                self.base_cursor
            )));
        }
        if at > self.base_cursor {
            self.flush_copy()?;
            self.flush_literal()?;
            let skipped = at - self.base_cursor;
            self.skip += skipped;
            self.stats.skipped += skipped;
        }
        self.flush_skip()?;
        self.flush_literal()?;
        self.copy += n;
        self.base_cursor = at + n;
        self.stats.copied += n;
        Ok(())
    }

    /// `bytes`, shared with the base at offset `at`: copied, unless they
    /// are short and fall inside a run of literals, where they are written
    /// as literals and the base bytes they stand for are skipped. A run of
    /// changed values with unchanged separators (the weights of a learning
    /// network) is then one skip and one literal rather than three
    /// operations a value, and its literals compress as one text. The
    /// composition is the same: a skip moves only the base, a literal only
    /// the output.
    fn copy_short(&mut self, at: u64, bytes: &[u8]) -> io::Result<()> {
        if self.literal.is_empty()
            || self.copy > 0
            || bytes.len() > SHORT_COPY_BYTES
            || at < self.base_cursor
        {
            return self.copy(at, bytes.len() as u64);
        }
        let end = at + bytes.len() as u64;
        self.skip += end - self.base_cursor;
        self.stats.skipped += end - self.base_cursor;
        self.base_cursor = end;
        self.literal(bytes)
    }

    fn literal(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.flush_copy()?;
        self.literal.extend_from_slice(bytes);
        self.stats.literal += bytes.len() as u64;
        if self.literal.len() >= LITERAL_FLUSH_BYTES {
            self.flush_skip()?;
            self.flush_literal()?;
        }
        Ok(())
    }

    fn finish(mut self) -> io::Result<(W, DeltaStats)> {
        self.flush_copy()?;
        self.flush_skip()?;
        self.flush_literal()?;
        self.out.write_all(&[OP_END])?;
        self.stats.ops += 1;
        Ok((self.out, self.stats))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    ObjOpen,
    ObjClose,
    ArrOpen,
    ArrClose,
    Colon,
    Comma,
    Str,
    Scalar,
    /// End of input (the raw bytes are trailing whitespace).
    Eof,
    /// Not JSON, a token longer than the encoder compares, or a read error.
    Invalid,
}

impl Kind {
    fn starts_value(self) -> bool {
        matches!(
            self,
            Kind::ObjOpen | Kind::ArrOpen | Kind::Str | Kind::Scalar
        )
    }

    fn closes(self) -> bool {
        matches!(self, Kind::ObjClose | Kind::ArrClose)
    }
}

fn is_whitespace(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

fn is_delimiter(byte: u8) -> bool {
    is_whitespace(byte) || matches!(byte, b'{' | b'}' | b'[' | b']' | b':' | b',' | b'"')
}

/// One JSON token at a time over a window of the input, with the raw bytes
/// it spans (its leading whitespace included), so equal tokens are equal
/// byte runs.
struct Tokens<R: Read> {
    reader: R,
    /// The window: `buf[..fill]` holds input from offset `offset`.
    buf: Vec<u8>,
    fill: usize,
    offset: u64,
    /// The current token is `buf[lo..hi]`.
    lo: usize,
    hi: usize,
    kind: Kind,
    eof: bool,
    /// The first read error (the input then ends there).
    error: Option<io::Error>,
}

impl<R: Read> Tokens<R> {
    fn new(reader: R) -> Self {
        let mut tokens = Self {
            reader,
            buf: vec![0; FIRST_WINDOW_BYTES],
            fill: 0,
            offset: 0,
            lo: 0,
            hi: 0,
            kind: Kind::Eof,
            eof: false,
            error: None,
        };
        tokens.advance();
        tokens
    }

    /// The current token's bytes.
    fn raw(&self) -> &[u8] {
        &self.buf[self.lo..self.hi]
    }

    /// Offset of the current token's first byte.
    fn start(&self) -> u64 {
        self.offset + self.lo as u64
    }

    /// Offset of the first byte after the current token.
    fn pos(&self) -> u64 {
        self.offset + self.hi as u64
    }

    /// Make `buf[at]` readable (moving the current token to the front of
    /// the window when it is full); `None` at the end of the input. The
    /// index may move: it is returned.
    fn available(&mut self, at: usize) -> Option<usize> {
        let mut at = at;
        while at >= self.fill {
            if self.eof || self.error.is_some() {
                return None;
            }
            if self.fill == self.buf.len() {
                let len = self.buf.len();
                let limit = MAX_TOKEN_BYTES + WINDOW_BYTES;
                if (len >= WINDOW_BYTES && self.lo >= len / 2) || (len == limit && self.lo > 0) {
                    // Most of the window is behind the current token: move
                    // the rest to the front.
                    let lo = self.lo;
                    self.buf.copy_within(lo..self.fill, 0);
                    self.offset += lo as u64;
                    self.fill -= lo;
                    self.hi -= lo;
                    at -= lo;
                    self.lo = 0;
                } else if len < limit {
                    // A token (or a shared run) as long as most of the
                    // window: grow it, up to the longest token compared.
                    self.buf.resize((len * 2).min(limit), 0);
                } else {
                    return None;
                }
            }
            match self.reader.read(&mut self.buf[self.fill..]) {
                Ok(0) => self.eof = true,
                Ok(n) => self.fill += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => self.error = Some(error),
            }
        }
        Some(at)
    }

    /// Extend the token while `keep` accepts its next byte: that byte
    /// (not taken), or `None` at the end of the input.
    fn scan(&mut self, keep: impl Fn(u8) -> bool) -> Option<u8> {
        loop {
            let at = self.available(self.hi)?;
            self.hi = at;
            let run = self.buf[self.hi..self.fill]
                .iter()
                .position(|byte| !keep(*byte));
            match run {
                Some(n) => {
                    self.hi += n;
                    return Some(self.buf[self.hi]);
                }
                None => self.hi = self.fill,
            }
        }
    }

    fn take_byte(&mut self) -> Option<u8> {
        let at = self.available(self.hi)?;
        self.hi = at + 1;
        Some(self.buf[at])
    }

    /// Read the next token (replacing the current one).
    fn advance(&mut self) {
        self.lo = self.hi;
        let first = self.scan(is_whitespace);
        if first.is_none() {
            self.kind = if self.error.is_some() || self.hi - self.lo > MAX_TOKEN_BYTES {
                Kind::Invalid
            } else {
                Kind::Eof
            };
            return;
        }
        let Some(first) = self.take_byte() else {
            self.kind = Kind::Invalid;
            return;
        };
        self.kind = match first {
            b'{' => Kind::ObjOpen,
            b'}' => Kind::ObjClose,
            b'[' => Kind::ArrOpen,
            b']' => Kind::ArrClose,
            b':' => Kind::Colon,
            b',' => Kind::Comma,
            b'"' => loop {
                match self.scan(|byte| byte != b'"' && byte != b'\\') {
                    Some(b'"') => {
                        self.take_byte();
                        break Kind::Str;
                    }
                    Some(_) => {
                        // An escape: the backslash and the byte it escapes.
                        self.take_byte();
                        if self.take_byte().is_none() {
                            break Kind::Invalid;
                        }
                    }
                    None => break Kind::Invalid,
                }
                if self.hi - self.lo > MAX_TOKEN_BYTES {
                    break Kind::Invalid;
                }
            },
            _ => match self.scan(|byte| !is_delimiter(byte)) {
                None if self.error.is_some() || self.hi - self.lo > MAX_TOKEN_BYTES => {
                    Kind::Invalid
                }
                _ if self.hi - self.lo > MAX_TOKEN_BYTES => Kind::Invalid,
                _ => Kind::Scalar,
            },
        };
    }

    /// The bytes after the current token, through `sink` (the current
    /// token's are the caller's).
    fn drain(&mut self, mut sink: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        loop {
            if let Some(error) = self.error.take() {
                return Err(error);
            }
            if self.hi < self.fill {
                sink(&self.buf[self.hi..self.fill])?;
                self.hi = self.fill;
            }
            if self.eof {
                return Ok(());
            }
            self.lo = self.hi;
            if self.available(self.hi).is_none() && self.error.is_none() {
                return Ok(());
            }
        }
    }
}

impl<R: Read + Seek> Tokens<R> {
    /// Continue from offset `at` (a token start a look-ahead found, or the
    /// one it started from): within the window when it still holds it.
    fn seek_to(&mut self, at: u64) -> io::Result<()> {
        if at >= self.offset && at <= self.offset + self.fill as u64 {
            self.hi = (at - self.offset) as usize;
        } else {
            self.reader.seek(SeekFrom::Start(at))?;
            self.offset = at;
            self.fill = 0;
            self.hi = 0;
            self.eof = false;
        }
        self.error = None;
        self.advance();
        Ok(())
    }
}

/// Why the walk stopped following the new snapshot's structure (its
/// current token not yet emitted), or failed.
enum Stop {
    Fallback,
    Io(io::Error),
}

impl From<io::Error> for Stop {
    fn from(error: io::Error) -> Self {
        Stop::Io(error)
    }
}

/// The lockstep walk of a base and a new snapshot.
struct Differ<'a, B: Read + Seek, N: Read, W: Write> {
    base: Tokens<B>,
    new: Tokens<N>,
    ops: &'a mut OpWriter<W>,
    /// The base can no longer be matched (not JSON, or unreadable): every
    /// new byte from here is literal, and the base is not read further.
    base_dead: bool,
    /// Base bytes look-aheads may still read (bounds a pathological input
    /// to about one more read of the base).
    lookahead_left: u64,
}

impl<B: Read + Seek, N: Read, W: Write> Differ<'_, B, N, W> {
    fn base_kind(&self) -> Kind {
        if self.base_dead {
            Kind::Invalid
        } else {
            self.base.kind
        }
    }

    fn advance_base(&mut self) {
        if !self.base_dead {
            self.base.advance();
            if self.base.kind == Kind::Invalid {
                self.base_dead = true;
            }
        }
    }

    /// The current tokens of both: copied when equal, else the new one
    /// literal. Both advance (the base bytes passed over are skipped by
    /// the next copy).
    fn pair(&mut self) -> Result<(), Stop> {
        if !self.base_dead && self.base.raw() == self.new.raw() {
            self.ops.copy_short(self.base.start(), self.new.raw())?;
        } else {
            self.ops.literal(self.new.raw())?;
        }
        self.advance_base();
        self.new.advance();
        Ok(())
    }

    /// The new token as literal bytes; the base stays.
    fn literal_token(&mut self) -> Result<(), Stop> {
        self.ops.literal(self.new.raw())?;
        self.new.advance();
        Ok(())
    }

    /// Pass over one whole value of the base.
    fn skip_base_value(&mut self) {
        let mut depth = 0usize;
        while !self.base_dead {
            match self.base.kind {
                Kind::Eof | Kind::Invalid => {
                    self.base_dead = true;
                    return;
                }
                Kind::ObjOpen | Kind::ArrOpen => depth += 1,
                Kind::ObjClose | Kind::ArrClose => depth = depth.saturating_sub(1),
                _ => {}
            }
            self.advance_base();
            if depth == 0 {
                return;
            }
        }
    }

    /// One whole value of the new snapshot, as literal bytes.
    fn literal_value(&mut self) -> Result<(), Stop> {
        let mut depth = 0usize;
        loop {
            match self.new.kind {
                Kind::Eof | Kind::Invalid => return Err(Stop::Fallback),
                Kind::ObjOpen | Kind::ArrOpen => depth += 1,
                Kind::ObjClose | Kind::ArrClose => {
                    if depth == 0 {
                        return Err(Stop::Fallback);
                    }
                    depth -= 1;
                }
                _ => {}
            }
            self.literal_token()?;
            if depth == 0 {
                return Ok(());
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<(), Stop> {
        if depth > MAX_DEPTH || !self.new.kind.starts_value() {
            return Err(Stop::Fallback);
        }
        match (self.new.kind, self.base_kind()) {
            (Kind::ObjOpen, Kind::ObjOpen) => {
                self.pair()?;
                self.object(depth + 1)
            }
            (Kind::ArrOpen, Kind::ArrOpen) => {
                self.pair()?;
                self.array(depth + 1)
            }
            (Kind::Str | Kind::Scalar, Kind::Str | Kind::Scalar) => self.pair(),
            (_, base) => {
                if base.starts_value() {
                    self.skip_base_value();
                }
                self.literal_value()
            }
        }
    }

    /// Pass over the rest of the base's current container, up to its close
    /// (left current).
    fn skip_base_rest(&mut self) {
        while !self.base_dead && !self.base.kind.closes() {
            match self.base.kind {
                Kind::Eof | Kind::Invalid => self.base_dead = true,
                kind if kind.starts_value() => self.skip_base_value(),
                _ => self.advance_base(),
            }
        }
    }

    fn close(&mut self, close: Kind) -> Result<(), Stop> {
        self.skip_base_rest();
        if self.base_kind() == close {
            self.pair()
        } else {
            self.literal_token()
        }
    }

    fn separator(&mut self) -> Result<(), Stop> {
        if self.base_kind() == Kind::Comma {
            self.pair()
        } else {
            self.literal_token()
        }
    }

    fn array(&mut self, depth: usize) -> Result<(), Stop> {
        loop {
            match self.new.kind {
                Kind::ArrClose => return self.close(Kind::ArrClose),
                Kind::Comma => self.separator()?,
                kind if kind.starts_value() => {
                    if self.equal_tokens() && self.copy_equal_run()? {
                        continue;
                    }
                    if self.base_kind().starts_value() {
                        self.value(depth)?;
                    } else {
                        self.literal_value()?;
                    }
                }
                _ => return Err(Stop::Fallback),
            }
        }
    }

    /// Whether both current tokens are the same token.
    fn equal_tokens(&self) -> bool {
        !self.base_dead && self.base.kind == self.new.kind && self.base.raw() == self.new.raw()
    }

    /// The fast path: from equal tokens at the start of a member or an
    /// element of the current container, copy the run of bytes both
    /// streams share up to its last comma of this container (outside
    /// strings and nested values), without tokenising it. Both continue
    /// after that comma, in the same container. `false`: the shared run
    /// holds no such comma, and nothing was copied.
    fn copy_equal_run(&mut self) -> Result<bool, Stop> {
        let mut copied = false;
        // Compared bytes from both streams' `lo` not yet copied, and the
        // container state after them (`lo` is at depth 0, outside a
        // string).
        let mut run = 0usize;
        let mut depth = 0usize;
        let mut in_string = false;
        let mut escaped = false;
        loop {
            let (Some(base_at), Some(new_at)) = (
                self.base.available(self.base.lo + run),
                self.new.available(self.new.lo + run),
            ) else {
                break;
            };
            let base = &self.base.buf[base_at..self.base.fill];
            let new = &self.new.buf[new_at..self.new.fill];
            let len = base.len().min(new.len());
            let mut at = 0;
            let mut comma = None;
            let mut closed = false;
            while at < len {
                let byte = base[at];
                if byte != new[at] {
                    break;
                }
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if byte == b'\\' {
                        escaped = true;
                    } else if byte == b'"' {
                        in_string = false;
                    }
                } else {
                    match byte {
                        b'"' => in_string = true,
                        b'[' | b'{' => depth += 1,
                        b']' | b'}' => {
                            if depth == 0 {
                                closed = true;
                                break;
                            }
                            depth -= 1;
                        }
                        b',' if depth == 0 => comma = Some(at),
                        _ => {}
                    }
                }
                at += 1;
            }
            match comma {
                Some(comma) => {
                    // Copy through the comma.
                    let through = run + comma + 1;
                    self.ops.copy(self.base.start(), through as u64)?;
                    self.base.lo += through;
                    self.base.hi = self.base.lo;
                    self.new.lo += through;
                    self.new.hi = self.new.lo;
                    run = at - comma - 1;
                    copied = true;
                }
                None => run += at,
            }
            if at < len || closed {
                break;
            }
            // The run reached the end of a window: read on.
        }
        if copied {
            self.advance_base();
            self.new.advance();
        }
        Ok(copied)
    }

    /// Look ahead in the base object, from its current key, for `key` among
    /// its next members: the offset of that key's token. The base is left
    /// where it was.
    fn find_key(&mut self, key: &[u8]) -> io::Result<Option<u64>> {
        if self.lookahead_left == 0 {
            return Ok(None);
        }
        let save = self.base.start();
        let limit = LOOKAHEAD_BYTES.min(self.lookahead_left);
        let mut found = None;
        let mut members = 0;
        while members < LOOKAHEAD_MEMBERS
            && self.base.pos() - save < limit
            && self.base.kind == Kind::Str
        {
            if trimmed(self.base.raw()) == trimmed(key) {
                found = Some(self.base.start());
                break;
            }
            members += 1;
            self.base.advance();
            if self.base.kind != Kind::Colon {
                break;
            }
            self.base.advance();
            // Pass over the member's value.
            let mut nesting = 0usize;
            loop {
                match self.base.kind {
                    Kind::Eof | Kind::Invalid => break,
                    Kind::ObjOpen | Kind::ArrOpen => nesting += 1,
                    Kind::ObjClose | Kind::ArrClose => nesting = nesting.saturating_sub(1),
                    _ => {}
                }
                self.base.advance();
                if nesting == 0 || self.base.pos() - save >= limit {
                    break;
                }
            }
            if self.base.kind != Kind::Comma {
                break;
            }
            self.base.advance();
        }
        self.lookahead_left = self
            .lookahead_left
            .saturating_sub(self.base.pos().saturating_sub(save));
        self.base.seek_to(save)?;
        Ok(found)
    }

    fn object(&mut self, depth: usize) -> Result<(), Stop> {
        loop {
            match self.new.kind {
                Kind::ObjClose => return self.close(Kind::ObjClose),
                Kind::Comma => self.separator()?,
                Kind::Str => {
                    if self.equal_tokens() && self.copy_equal_run()? {
                        continue;
                    }
                    let base_is_key = self.base_kind() == Kind::Str;
                    let mut matched =
                        base_is_key && trimmed(self.base.raw()) == trimmed(self.new.raw());
                    if base_is_key && !matched {
                        let key = self.new.raw().to_vec();
                        match self.find_key(&key) {
                            Ok(Some(at)) => {
                                // Base members the new snapshot no longer
                                // has here: the next copy skips them.
                                match self.base.seek_to(at) {
                                    Ok(()) => matched = self.base.kind == Kind::Str,
                                    Err(_) => self.base_dead = true,
                                }
                            }
                            Ok(None) => {}
                            Err(_) => self.base_dead = true,
                        }
                    }
                    if matched {
                        self.pair()?; // the key
                        if self.new.kind != Kind::Colon {
                            return Err(Stop::Fallback);
                        }
                        if self.base_kind() == Kind::Colon {
                            self.pair()?;
                            self.value(depth)?;
                        } else {
                            self.literal_token()?;
                            self.literal_value()?;
                        }
                    } else {
                        // A member the base does not have here.
                        self.literal_token()?;
                        if self.new.kind != Kind::Colon {
                            return Err(Stop::Fallback);
                        }
                        self.literal_token()?;
                        self.literal_value()?;
                    }
                }
                _ => return Err(Stop::Fallback),
            }
        }
    }
}

fn trimmed(raw: &[u8]) -> &[u8] {
    let start = raw
        .iter()
        .position(|byte| !is_whitespace(*byte))
        .unwrap_or(raw.len());
    &raw[start..]
}

/// Encode the delta of `new` against `base` into `out` as a delta file
/// (header, then the zstd operation stream). `header` names the base and
/// the composed snapshot; `new` must have exactly `header.bytes` bytes (a
/// shorter or longer input fails the encode). Blocking.
pub fn encode<B, N, W>(base: B, new: N, header: &DeltaHeader, out: W) -> io::Result<(W, DeltaStats)>
where
    B: Read + Seek,
    N: Read,
    W: Write,
{
    let mut out = out;
    let header_json = serde_json::to_vec(header).map_err(io::Error::other)?;
    out.write_all(&DELTA_MAGIC)?;
    out.write_all(&(header_json.len() as u32).to_le_bytes())?;
    out.write_all(&header_json)?;
    let encoder = zstd::stream::write::Encoder::new(CountingWriter::new(out), ZSTD_LEVEL)?;
    let mut ops = OpWriter::new(encoder);
    let base = Tokens::new(base);
    let base_dead = base.kind == Kind::Invalid;
    let mut differ = Differ {
        base,
        new: Tokens::new(new),
        ops: &mut ops,
        base_dead,
        lookahead_left: header.base_bytes.saturating_add(LOOKAHEAD_BYTES),
    };
    let walked = if differ.new.kind.starts_value() {
        differ.value(0)
    } else {
        Err(Stop::Fallback)
    };
    if let Err(Stop::Io(error)) = walked {
        return Err(error);
    }
    // Whatever follows (trailing whitespace, or the rest of an input the
    // walk stopped following) is literal, but for trailing whitespace both
    // share.
    if differ.new.kind == Kind::Eof
        && differ.base_kind() == Kind::Eof
        && differ.base.raw() == differ.new.raw()
    {
        differ
            .ops
            .copy(differ.base.start(), differ.new.raw().len() as u64)?;
    } else {
        differ.ops.literal(differ.new.raw())?;
        let ops = &mut *differ.ops;
        differ.new.drain(|bytes| ops.literal(bytes))?;
    }
    let new_bytes = differ.new.pos();
    drop(differ);
    let (encoder, mut stats) = ops.finish()?;
    let counting = encoder.finish()?;
    if new_bytes != header.bytes {
        return Err(invalid(format!(
            "the delta's snapshot has {new_bytes} bytes, not the {} its header names",
            header.bytes
        )));
    }
    stats.file_bytes = 8 + 4 + header_json.len() as u64 + counting.written;
    Ok((counting.inner, stats))
}

struct CountingWriter<W> {
    inner: W,
    written: u64,
}

impl<W> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Read a delta file's header (the file positioned after it), or `None`
/// when the file is not a delta (it does not start with [`DELTA_MAGIC`]).
pub fn read_header(file: &mut impl Read) -> io::Result<Option<DeltaHeader>> {
    let mut magic = [0u8; 8];
    let mut got = 0;
    while got < magic.len() {
        let n = file.read(&mut magic[got..])?;
        if n == 0 {
            return Ok(None);
        }
        got += n;
    }
    if magic != DELTA_MAGIC {
        return Ok(None);
    }
    let mut len = [0u8; 4];
    file.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len);
    if len > MAX_HEADER_BYTES {
        return Err(invalid("the delta header is too long"));
    }
    let mut json = vec![0u8; len as usize];
    file.read_exact(&mut json)?;
    let header: DeltaHeader =
        serde_json::from_slice(&json).map_err(|error| invalid(error.to_string()))?;
    if header.version != DELTA_VERSION {
        return Err(invalid(format!(
            "delta format {} is not supported",
            header.version
        )));
    }
    Ok(Some(header))
}

/// The snapshot a delta and its base compose, read front to back.
pub struct Composed<B: Read + Seek, O: Read> {
    base: BufReader<B>,
    ops: O,
    /// Bytes left in the current COPY or LIT operation.
    copy_left: u64,
    literal_left: u64,
    done: bool,
    produced: u64,
    expected: u64,
}

impl<B: Read + Seek, O: Read> Composed<B, O> {
    pub fn new(base: B, ops: O, expected: u64) -> Self {
        Self {
            base: BufReader::with_capacity(READ_BUFFER_BYTES, base),
            ops,
            copy_left: 0,
            literal_left: 0,
            done: false,
            produced: 0,
            expected,
        }
    }

    fn next_op(&mut self) -> io::Result<()> {
        loop {
            let mut tag = [0u8; 1];
            self.ops.read_exact(&mut tag)?;
            match tag[0] {
                OP_END => {
                    self.done = true;
                    if self.produced != self.expected {
                        return Err(invalid(format!(
                            "the delta composed {} bytes, not the {} it names",
                            self.produced, self.expected
                        )));
                    }
                    return Ok(());
                }
                OP_COPY => {
                    self.copy_left = read_varint(&mut self.ops)?;
                    return Ok(());
                }
                OP_LIT => {
                    self.literal_left = read_varint(&mut self.ops)?;
                    return Ok(());
                }
                OP_SKIP => {
                    let n = read_varint(&mut self.ops)?;
                    let n = i64::try_from(n).map_err(|_| invalid("a delta skip is too long"))?;
                    self.base.seek_relative(n)?;
                }
                other => return Err(invalid(format!("unknown delta operation {other}"))),
            }
        }
    }
}

impl<B: Read + Seek, O: Read> Read for Composed<B, O> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            if self.copy_left > 0 {
                let want = self.copy_left.min(buf.len() as u64) as usize;
                let n = self.base.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the delta's base ended early",
                    ));
                }
                self.copy_left -= n as u64;
                self.produced += n as u64;
                return Ok(n);
            }
            if self.literal_left > 0 {
                let want = self.literal_left.min(buf.len() as u64) as usize;
                let n = self.ops.read(&mut buf[..want])?;
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the delta ended inside a literal",
                    ));
                }
                self.literal_left -= n as u64;
                self.produced += n as u64;
                return Ok(n);
            }
            if self.done {
                return Ok(0);
            }
            self.next_op()?;
        }
    }
}

type ComposedFile =
    Composed<std::fs::File, zstd::stream::read::Decoder<'static, BufReader<std::fs::File>>>;

/// A snapshot file opened for its bytes: a full file as it is, a delta
/// composed with its base.
pub enum SnapshotReader {
    Full(std::fs::File),
    Delta(Box<ComposedFile>),
}

impl Read for SnapshotReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            SnapshotReader::Full(file) => file.read(buf),
            SnapshotReader::Delta(composed) => composed.read(buf),
        }
    }
}

/// A snapshot file opened by [`open_snapshot`].
pub struct OpenedSnapshot {
    pub reader: SnapshotReader,
    /// Length of the snapshot (a delta's composed length).
    pub len: u64,
    /// The delta's header, for a delta (unused by the binary's own copy of
    /// this module).
    #[allow(dead_code)]
    pub delta: Option<DeltaHeader>,
}

/// Open a snapshot file for its bytes. A delta file (it starts with
/// [`DELTA_MAGIC`]) is composed with its base, which must be in the same
/// directory and of the size the delta names; any other file is read as it
/// is. Blocking.
pub fn open_snapshot(path: &Path) -> io::Result<OpenedSnapshot> {
    let mut file = std::fs::File::open(path)?;
    let Some(header) = read_header(&mut file)? else {
        file.seek(SeekFrom::Start(0))?;
        let len = file.metadata()?.len();
        return Ok(OpenedSnapshot {
            reader: SnapshotReader::Full(file),
            len,
            delta: None,
        });
    };
    let base_path = base_path_of(path, &header)?;
    let base = std::fs::File::open(&base_path).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "the delta's base {} cannot be opened: {error}",
                base_path.display()
            ),
        )
    })?;
    let base_len = base.metadata()?.len();
    if base_len != header.base_bytes {
        return Err(invalid(format!(
            "the delta's base {} has {base_len} bytes, not the {} it names",
            base_path.display(),
            header.base_bytes
        )));
    }
    let ops = zstd::stream::read::Decoder::with_buffer(BufReader::with_capacity(
        READ_BUFFER_BYTES,
        file,
    ))?;
    let len = header.bytes;
    Ok(OpenedSnapshot {
        reader: SnapshotReader::Delta(Box::new(Composed::new(base, ops, len))),
        len,
        delta: Some(header),
    })
}

/// The base file a delta at `path` names: a plain file name in its
/// directory (never a path elsewhere).
pub fn base_path_of(path: &Path, header: &DeltaHeader) -> io::Result<PathBuf> {
    let name = Path::new(&header.base_file);
    let mut components = name.components();
    let plain = matches!(
        (components.next(), components.next()),
        (Some(std::path::Component::Normal(_)), None)
    );
    if !plain {
        return Err(invalid(format!(
            "the delta names a base outside its directory: {:?}",
            header.base_file
        )));
    }
    Ok(path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(&header.base_file))
}

/// Whether the file at `path` is a delta (blocking; `false` when it cannot
/// be read).
pub fn is_delta_file(path: &Path) -> bool {
    std::fs::File::open(path)
        .and_then(|mut file| read_header(&mut file))
        .is_ok_and(|header| header.is_some())
}

/// The delta file name of backup file name `file` (`...snapshot.json`).
pub fn delta_file_name(file: &str) -> String {
    match file.strip_suffix(".snapshot.json") {
        Some(stem) => format!("{stem}{DELTA_EXTENSION}"),
        None => format!("{file}.delta"),
    }
}

/// Encode a delta of `new` against the base file `base_path` (of
/// `base_bytes` bytes and SHA-256 `base_sha256`, as its catalog entry
/// records) into `out`, an empty file opened for writing, then flush it.
/// `new` must have `new_bytes` bytes. Blocking. (Tests and tools: unused
/// by the binary's own copy of this module.)
#[allow(dead_code)]
pub fn encode_file(
    base_path: &Path,
    base_bytes: u64,
    base_sha256: &str,
    new: impl Read,
    new_bytes: u64,
    new_sha256: &str,
    out: std::fs::File,
) -> io::Result<DeltaStats> {
    let base = std::fs::File::open(base_path)?;
    let len = base.metadata()?.len();
    if len != base_bytes {
        return Err(invalid(format!(
            "the base {} has {len} bytes, not the {base_bytes} recorded",
            base_path.display()
        )));
    }
    let header = DeltaHeader {
        version: DELTA_VERSION,
        base_file: base_path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        base_bytes,
        base_sha256: base_sha256.to_owned(),
        bytes: new_bytes,
        sha256: new_sha256.to_owned(),
    };
    encode_open_file(base, &header, new, out)
}

/// [`encode_file`] with the base already open (checked against
/// `header.base_bytes` by the caller) and the header given. Blocking.
pub fn encode_open_file(
    base: std::fs::File,
    header: &DeltaHeader,
    new: impl Read,
    out: std::fs::File,
) -> io::Result<DeltaStats> {
    let (writer, stats) = encode(
        base,
        new,
        header,
        io::BufWriter::with_capacity(READ_BUFFER_BYTES, out),
    )?;
    let file = writer.into_inner().map_err(|error| error.into_error())?;
    file.sync_all()?;
    Ok(stats)
}

/// A blocking [`Read`] over byte chunks sent on a channel (an encoder fed by
/// an async transfer). The input ends when the sender is dropped.
pub struct ChannelReader {
    receiver: tokio::sync::mpsc::Receiver<Vec<u8>>,
    current: Vec<u8>,
    offset: usize,
}

impl ChannelReader {
    pub fn new(receiver: tokio::sync::mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            receiver,
            current: Vec::new(),
            offset: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.offset >= self.current.len() {
            match self.receiver.blocking_recv() {
                Some(chunk) => {
                    self.current = chunk;
                    self.offset = 0;
                }
                None => return Ok(0),
            }
        }
        let n = (self.current.len() - self.offset).min(buf.len());
        buf[..n].copy_from_slice(&self.current[self.offset..self.offset + n]);
        self.offset += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn header_for(base: &[u8], new: &[u8]) -> DeltaHeader {
        DeltaHeader {
            version: DELTA_VERSION,
            base_file: "base.snapshot.json".to_owned(),
            base_bytes: base.len() as u64,
            base_sha256: sha(base),
            bytes: new.len() as u64,
            sha256: sha(new),
        }
    }

    /// Encode `new` against `base` in memory and compose it back.
    fn round_trip(base: &[u8], new: &[u8]) -> (Vec<u8>, DeltaStats) {
        let header = header_for(base, new);
        let (delta, stats) =
            encode(io::Cursor::new(base.to_vec()), new, &header, Vec::new()).expect("encodes");
        let mut cursor = io::Cursor::new(delta.clone());
        let read = read_header(&mut cursor).expect("header").expect("a delta");
        assert_eq!(read, header);
        let ops = zstd::stream::read::Decoder::new(cursor).expect("zstd");
        let mut composed = Vec::new();
        Composed::new(io::Cursor::new(base.to_vec()), ops, new.len() as u64)
            .read_to_end(&mut composed)
            .expect("composes");
        assert_eq!(stats.file_bytes, delta.len() as u64);
        assert_eq!(stats.copied + stats.literal, new.len() as u64);
        (composed, stats)
    }

    fn check(base: &str, new: &str) -> DeltaStats {
        let (composed, stats) = round_trip(base.as_bytes(), new.as_bytes());
        assert_eq!(
            String::from_utf8_lossy(&composed),
            new,
            "composed from base {base:?}"
        );
        stats
    }

    #[test]
    fn composing_reproduces_every_kind_of_change_exactly() {
        let base = r#"{"net":{"a":1,"b":[1,2,3]},"t":5,"w":[0.5,0.25,0.125],"s":"x"}"#;
        for new in [
            base,
            // A scalar changed.
            r#"{"net":{"a":2,"b":[1,2,3]},"t":5,"w":[0.5,0.25,0.125],"s":"x"}"#,
            // Arrays grew and shrank.
            r#"{"net":{"a":1,"b":[1,2,3,4,5]},"t":5,"w":[0.5],"s":"x"}"#,
            // A key added, one removed, one renamed.
            r#"{"net":{"a":1,"z":true,"b":[1,2,3]},"w":[0.5,0.25,0.125],"s2":"x"}"#,
            // Keys reordered.
            r#"{"t":5,"net":{"b":[1,2,3],"a":1},"s":"x","w":[0.5,0.25,0.125]}"#,
            // A value changed type.
            r#"{"net":[1,2],"t":{"x":5},"w":"none","s":null}"#,
            // Whitespace and a pretty layout.
            "{\n  \"net\": {\"a\": 1, \"b\": [1, 2, 3]},\n  \"t\": 5\n}\n",
            // Not JSON at all, truncated, trailing bytes, and empty.
            "not json {[",
            r#"{"net":{"a":1,"b":[1,2"#,
            r#"{"net":{"a":1}} trailing"#,
            "",
            // Strings with escapes and structural characters.
            r#"{"net":{"a":"q\"u}o,t[e","b":[]},"t":"\\"}"#,
        ] {
            check(base, new);
        }
    }

    #[test]
    fn unchanged_input_is_all_copied_and_small() {
        let base = format!(
            "{{\"w\":[{}]}}",
            (0..50_000)
                .map(|i| format!("{}", i as f64 * 0.001))
                .collect::<Vec<_>>()
                .join(",")
        );
        let stats = check(&base, &base);
        assert_eq!(stats.literal, 0);
        // The header (two SHA-256 digests) and two operations.
        assert!(stats.file_bytes < 400, "{stats:?}");
    }

    #[test]
    fn scattered_changes_cost_about_their_own_size() {
        let values = (0..100_000)
            .map(|i| format!("{:.6}", i as f64 * 0.37))
            .collect::<Vec<_>>();
        let base = format!("{{\"w\":[{}]}}", values.join(","));
        let mut changed = values.clone();
        for value in changed.iter_mut().step_by(100) {
            *value = "9.999999".to_owned();
        }
        let new = format!("{{\"w\":[{}]}}", changed.join(","));
        let stats = check(&base, &new);
        assert!(stats.literal <= 1_000 * 9, "{stats:?}");
        assert!(
            stats.file_bytes * 20 < new.len() as u64,
            "a 1 % change gives a delta under 5 % of the size: {stats:?} of {}",
            new.len()
        );
    }

    #[test]
    fn a_base_that_is_not_json_still_composes_exactly() {
        check("\u{0}garbage", r#"{"a":[1,2,3]}"#);
        check(r#"{"a":[1,2"#, r#"{"a":[1,2,3],"b":4}"#);
        check(r#"{"a":"unterminated"#, r#"{"a":"unterminated","b":1}"#);
    }

    #[test]
    fn random_mutations_always_compose_exactly() {
        fn value(rng: &mut fastrand::Rng, depth: u32) -> String {
            match if depth > 3 {
                rng.u32(0..3)
            } else {
                rng.u32(0..5)
            } {
                0 => format!("{}", rng.f64() * 100.0),
                1 => format!("\"s{}\"", rng.u32(0..20)),
                2 => ["true", "false", "null"][rng.usize(0..3)].to_owned(),
                3 => format!(
                    "[{}]",
                    (0..rng.usize(0..6))
                        .map(|_| value(rng, depth + 1))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
                _ => format!(
                    "{{{}}}",
                    (0..rng.usize(0..6))
                        .map(|i| format!("\"k{}\":{}", i + rng.usize(0..2), value(rng, depth + 1)))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            }
        }
        let mut rng = fastrand::Rng::with_seed(0x0d17_a001);
        for _ in 0..2_000 {
            let base = value(&mut rng, 0);
            let mut new = if rng.bool() {
                base.clone().into_bytes()
            } else {
                value(&mut rng, 0).into_bytes()
            };
            for _ in 0..rng.usize(0..4) {
                if new.is_empty() {
                    break;
                }
                let at = rng.usize(0..new.len());
                match rng.u32(0..3) {
                    0 => new[at] = b"0123456789,[]{}\":ab\\ "[rng.usize(0..21)],
                    1 => {
                        new.remove(at);
                    }
                    _ => new.insert(at, b"7,]}\" "[rng.usize(0..6)]),
                }
            }
            let (composed, _) = round_trip(base.as_bytes(), &new);
            assert_eq!(composed, new, "base {base}");
        }
    }

    #[test]
    fn an_input_of_the_wrong_length_is_refused() {
        let base = br#"{"a":1}"#;
        let new = br#"{"a":2}"#;
        let mut header = header_for(base, new);
        header.bytes += 1;
        let error = encode(
            io::Cursor::new(base.to_vec()),
            &new[..],
            &header,
            Vec::new(),
        )
        .expect_err("the length is checked");
        assert!(error.to_string().contains("bytes"), "{error}");
    }

    #[test]
    fn a_tampered_delta_never_composes_quietly() {
        let base = br#"{"a":[1,2,3],"b":"x"}"#;
        let new = br#"{"a":[1,2,4],"b":"x"}"#;
        let header = header_for(base, new);
        let encoded = || {
            let (delta, _) = encode(
                io::Cursor::new(base.to_vec()),
                &new[..],
                &header,
                Vec::new(),
            )
            .unwrap();
            let mut cursor = io::Cursor::new(delta);
            read_header(&mut cursor).unwrap();
            zstd::stream::read::Decoder::new(cursor).unwrap()
        };
        // A delta that claims more bytes than its operations make.
        assert!(
            Composed::new(
                io::Cursor::new(base.to_vec()),
                encoded(),
                new.len() as u64 + 1
            )
            .read_to_end(&mut Vec::new())
            .is_err()
        );
        // A base shorter than the copies need.
        assert!(
            Composed::new(io::Cursor::new(b"{".to_vec()), encoded(), new.len() as u64)
                .read_to_end(&mut Vec::new())
                .is_err()
        );
    }

    #[test]
    fn files_open_as_full_or_composed_and_a_base_never_escapes_its_directory() {
        let dir = std::env::temp_dir().join(format!(
            "aarnn-delta-open-{}-{}",
            std::process::id(),
            fastrand::u32(..)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let base = br#"{"net":{"x":1},"w":[1,2,3]}"#;
        let new = br#"{"net":{"x":2},"w":[1,2,3,4]}"#;
        let base_path = dir.join("b00000001-l0.snapshot.json");
        std::fs::write(&base_path, base).unwrap();
        let delta_path = dir.join(delta_file_name("b00000002-l0.snapshot.json"));
        assert!(
            delta_path
                .to_string_lossy()
                .ends_with("b00000002-l0.snapshot.delta")
        );
        let out = std::fs::File::create_new(&delta_path).unwrap();
        let stats = encode_file(
            &base_path,
            base.len() as u64,
            &sha(base),
            &new[..],
            new.len() as u64,
            &sha(new),
            out,
        )
        .expect("encodes");
        assert_eq!(stats.copied + stats.literal, new.len() as u64);
        assert_eq!(
            stats.file_bytes,
            std::fs::metadata(&delta_path).unwrap().len()
        );
        let mut opened = open_snapshot(&delta_path).expect("opens");
        assert_eq!(opened.len, new.len() as u64);
        assert_eq!(
            opened.delta.as_ref().map(|header| header.sha256.clone()),
            Some(sha(new))
        );
        let mut bytes = Vec::new();
        opened.reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, new);
        let mut full = open_snapshot(&base_path).expect("opens");
        assert!(full.delta.is_none());
        let mut bytes = Vec::new();
        full.reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, base);
        assert!(is_delta_file(&delta_path));
        assert!(!is_delta_file(&base_path));
        // A changed base is refused by its size before anything is read.
        std::fs::write(&base_path, b"{}").unwrap();
        assert!(open_snapshot(&delta_path).is_err());
        let mut header = header_for(base, new);
        for name in ["../escape", "/abs", "a/b", ""] {
            header.base_file = name.to_owned();
            assert!(base_path_of(&delta_path, &header).is_err(), "{name}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_channel_reader_feeds_an_encoder_on_a_blocking_thread() {
        let base = br#"{"w":[1,2,3],"t":1}"#.to_vec();
        let new = br#"{"w":[1,2,3,4],"t":2}"#.to_vec();
        let header = header_for(&base, &new);
        let (sender, receiver) = tokio::sync::mpsc::channel(2);
        let encoder = std::thread::spawn({
            let base = base.clone();
            move || {
                encode(
                    io::Cursor::new(base),
                    ChannelReader::new(receiver),
                    &header,
                    Vec::new(),
                )
            }
        });
        for chunk in new.chunks(3) {
            sender.blocking_send(chunk.to_vec()).unwrap();
        }
        drop(sender);
        let (delta, _) = encoder.join().unwrap().expect("encodes");
        let mut cursor = io::Cursor::new(delta);
        read_header(&mut cursor).unwrap();
        let mut composed = Vec::new();
        Composed::new(
            io::Cursor::new(base),
            zstd::stream::read::Decoder::new(cursor).unwrap(),
            new.len() as u64,
        )
        .read_to_end(&mut composed)
        .unwrap();
        assert_eq!(composed, new);
    }

    /// The proof that a full restore is always available from a base and
    /// one delta: a network that grows (new cells, morphology, pruning) and
    /// learns (plasticity, homeostat, neuromodulation) is backed up as its
    /// owner exports it (compact JSON), then as deltas of that base after
    /// more and more steps. Each delta composes the later export byte for
    /// byte, and the runner restored from the composition is the live
    /// runner, and stays so as both run on.
    #[cfg(all(feature = "morpho", feature = "growth3d"))]
    #[test]
    fn a_grown_and_learned_network_restores_exactly_from_base_and_delta() {
        use crate::runner::ownership_tests::{
            comparable_simulation, drive, growth_heavy_snapshot, runner_from_snapshot,
        };
        let export = |r: &crate::runner::Runner| serde_json::to_vec(&r.snapshot()).unwrap();
        let cells = |bytes: &[u8]| -> usize {
            let value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
            value["topo"]["layers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|layer| layer.as_array().map_or(0, Vec::len))
                .sum()
        };
        let mut live = runner_from_snapshot(&growth_heavy_snapshot(), None);
        let mut t = 0;
        let run = |r: &mut crate::runner::Runner, steps: usize, t: &mut usize| {
            for _ in 0..steps {
                let x = drive(*t, r.net.num_sensory_neurons);
                r.step(Some(&x));
                *t += 1;
            }
        };
        run(&mut live, 40, &mut t);
        let base = export(&live);
        let base_value: serde_json::Value = serde_json::from_slice(&base).unwrap();
        let mut sizes = vec![cells(&base)];
        for steps in [20, 60, 120] {
            run(&mut live, steps, &mut t);
            let new = export(&live);
            sizes.push(cells(&new));
            let new_value: serde_json::Value = serde_json::from_slice(&new).unwrap();
            assert_ne!(base_value["w_hh_rec"], new_value["w_hh_rec"], "it learned");
            let (composed, stats) = round_trip(&base, &new);
            assert_eq!(sha(&composed), sha(&new), "bit for bit after {t} steps");
            assert!(
                stats.file_bytes < new.len() as u64,
                "the delta is smaller than the snapshot: {stats:?} of {}",
                new.len()
            );
            let mut restored = runner_from_snapshot(std::str::from_utf8(&composed).unwrap(), None);
            assert_eq!(
                comparable_simulation(&restored),
                comparable_simulation(&live),
                "the restored runner is the live one after {t} steps"
            );
            let mut twin = runner_from_snapshot(std::str::from_utf8(&new).unwrap(), None);
            let mut t_twin = t;
            run(&mut restored, 15, &mut t.clone());
            run(&mut twin, 15, &mut t_twin);
            assert_eq!(
                comparable_simulation(&restored),
                comparable_simulation(&twin),
                "and runs on as the full snapshot does"
            );
        }
        assert!(
            sizes.windows(2).any(|pair| pair[0] != pair[1]),
            "the network grew or was pruned between backups: {sizes:?}"
        );
    }
}
