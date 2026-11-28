// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Minimal, bounded reader for the eLife source-data workbooks (Office Open
//! XML spreadsheets). It reads a ZIP central directory, inflates the parts it
//! needs (stored or deflate, CRC-checked) and parses cell values from the
//! sheet XML. Formulas are not evaluated: the cached value `<v>` is used.
//! Downloaded files are untrusted input, so every size is bounded before
//! allocation.

use std::collections::BTreeMap;
use std::io::Read;

/// Largest uncompressed part accepted (the biggest eLife part is ~2 MiB).
const MAX_PART_BYTES: u64 = 64 << 20;
/// Largest number of ZIP entries accepted.
const MAX_ENTRIES: usize = 4096;

#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn err<T>(msg: impl Into<String>) -> Result<T, Error> {
    Err(Error(msg.into()))
}

fn u16_at(b: &[u8], i: usize) -> Result<u16, Error> {
    b.get(i..i + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| Error("zip: truncated".into()))
}

fn u32_at(b: &[u8], i: usize) -> Result<u32, Error> {
    b.get(i..i + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| Error("zip: truncated".into()))
}

struct Entry {
    name: String,
    method: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    local_offset: u64,
}

/// An opened workbook archive held in memory.
pub struct Archive {
    bytes: Vec<u8>,
    entries: Vec<Entry>,
}

impl Archive {
    pub fn open(bytes: Vec<u8>) -> Result<Self, Error> {
        // End of central directory: signature 0x06054b50, within the last
        // 64 KiB + 22 bytes (maximum comment length).
        let n = bytes.len();
        if n < 22 {
            return err("zip: file too small");
        }
        let lo = n.saturating_sub(22 + 65_535);
        let eocd = (lo..=n - 22)
            .rev()
            .find(|&i| bytes[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
            .ok_or_else(|| Error("zip: no end of central directory".into()))?;
        let count = u16_at(&bytes, eocd + 10)? as usize;
        let cd_size = u32_at(&bytes, eocd + 12)? as usize;
        let cd_off = u32_at(&bytes, eocd + 16)? as usize;
        if count > MAX_ENTRIES || cd_off.checked_add(cd_size).is_none_or(|e| e > n) {
            return err("zip: central directory out of bounds");
        }
        let mut entries = Vec::with_capacity(count);
        let mut p = cd_off;
        for _ in 0..count {
            if u32_at(&bytes, p)? != 0x0201_4b50 {
                return err("zip: bad central directory record");
            }
            let method = u16_at(&bytes, p + 10)?;
            let crc = u32_at(&bytes, p + 16)?;
            let compressed = u32_at(&bytes, p + 20)? as u64;
            let size = u32_at(&bytes, p + 24)? as u64;
            let name_len = u16_at(&bytes, p + 28)? as usize;
            let extra_len = u16_at(&bytes, p + 30)? as usize;
            let comment_len = u16_at(&bytes, p + 32)? as usize;
            let local_offset = u32_at(&bytes, p + 42)? as u64;
            let name = bytes
                .get(p + 46..p + 46 + name_len)
                .ok_or_else(|| Error("zip: truncated name".into()))?;
            entries.push(Entry {
                name: String::from_utf8_lossy(name).into_owned(),
                method,
                crc,
                compressed,
                size,
                local_offset,
            });
            p += 46 + name_len + extra_len + comment_len;
        }
        Ok(Self { bytes, entries })
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|e| e.name.as_str())
    }

    /// Inflate one part by name; `None` when the archive has no such part.
    pub fn part(&self, name: &str) -> Result<Option<Vec<u8>>, Error> {
        let Some(e) = self.entries.iter().find(|e| e.name == name) else {
            return Ok(None);
        };
        if e.size > MAX_PART_BYTES || e.compressed > MAX_PART_BYTES {
            return err(format!("zip: part {name} exceeds the size bound"));
        }
        let lo = e.local_offset as usize;
        if u32_at(&self.bytes, lo)? != 0x0403_4b50 {
            return err("zip: bad local header");
        }
        let name_len = u16_at(&self.bytes, lo + 26)? as usize;
        let extra_len = u16_at(&self.bytes, lo + 28)? as usize;
        let start = lo + 30 + name_len + extra_len;
        let data = self
            .bytes
            .get(start..start + e.compressed as usize)
            .ok_or_else(|| Error("zip: part data out of bounds".into()))?;
        let out = match e.method {
            0 => data.to_vec(),
            8 => {
                let mut out = Vec::with_capacity(e.size as usize);
                flate2::read::DeflateDecoder::new(data)
                    .take(MAX_PART_BYTES + 1)
                    .read_to_end(&mut out)
                    .map_err(|x| Error(format!("zip: inflate {name}: {x}")))?;
                out
            }
            m => return err(format!("zip: unsupported compression method {m}")),
        };
        if out.len() as u64 != e.size {
            return err(format!("zip: part {name} has the wrong size"));
        }
        let mut crc = flate2::Crc::new();
        crc.update(&out);
        if crc.sum() != e.crc {
            return err(format!("zip: CRC mismatch in {name}"));
        }
        Ok(Some(out))
    }
}

/// Decode the five XML entities and numeric character references.
fn unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(j) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let ent = &tail[1..j];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if ent.starts_with("#x") => u32::from_str_radix(&ent[2..], 16)
                .ok()
                .and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => out.push(c),
            None => out.push_str(&tail[..=j]),
        }
        rest = &tail[j + 1..];
    }
    out.push_str(rest);
    out
}

/// Tag scanner over well-formed spreadsheet XML: yields (tag text, offset of
/// the byte after `>`). Comments and processing instructions are skipped.
struct Tags<'a> {
    s: &'a str,
    p: usize,
}

impl<'a> Iterator for Tags<'a> {
    type Item = (&'a str, usize);
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let i = self.s[self.p..].find('<')? + self.p;
            let j = self.s[i..].find('>')? + i;
            self.p = j + 1;
            let tag = &self.s[i + 1..j];
            if tag.starts_with('?') || tag.starts_with('!') {
                continue;
            }
            return Some((tag, j + 1));
        }
    }
}

fn tag_name(tag: &str) -> &str {
    let t = tag.trim_start_matches('/');
    let end = t
        .find(|c: char| c.is_whitespace() || c == '/')
        .unwrap_or(t.len());
    let name = &t[..end];
    // Drop a namespace prefix (`x:c` -> `c`).
    name.rsplit(':').next().unwrap_or(name)
}

fn attr<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(i) = rest.find(key) {
        let before_ok = i == 0 || rest.as_bytes()[i - 1].is_ascii_whitespace();
        let after = &rest[i + key.len()..];
        if before_ok && after.starts_with('=') {
            let q = after.as_bytes().get(1).copied()?;
            if q == b'"' || q == b'\'' {
                let body = &after[2..];
                let end = body.find(q as char)?;
                return Some(&body[..end]);
            }
        }
        rest = &rest[i + key.len()..];
    }
    None
}

/// Text content of every `<t>` inside `[from, to)`.
fn text_runs(s: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut tags = Tags { s, p: from };
    while let Some((tag, after)) = tags.next() {
        if after > to {
            break;
        }
        if !tag.starts_with('/') && tag_name(tag) == "t" && !tag.ends_with('/') {
            if let Some(k) = s[after..].find("</") {
                out.push_str(&unescape(&s[after..after + k]));
            }
        }
    }
    out
}

fn shared_strings(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut tags = Tags { s: xml, p: 0 };
    let mut start = None;
    while let Some((tag, after)) = tags.next() {
        match (tag.starts_with('/'), tag_name(tag)) {
            (false, "si") if tag.ends_with('/') => out.push(String::new()),
            (false, "si") => start = Some(after),
            (true, "si") => {
                if let Some(a) = start.take() {
                    out.push(text_runs(xml, a, after));
                }
            }
            _ => {}
        }
    }
    out
}

/// Zero-based (row, column) of an A1-style reference.
fn cell_ref(r: &str) -> Option<(usize, usize)> {
    let split = r.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = r.split_at(split);
    let mut col = 0usize;
    for ch in letters.chars() {
        if !ch.is_ascii_uppercase() {
            return None;
        }
        col = col
            .checked_mul(26)?
            .checked_add((ch as u8 - b'A' + 1) as usize)?;
    }
    let row: usize = digits.parse().ok()?;
    Some((row.checked_sub(1)?, col.checked_sub(1)?))
}

/// One worksheet: sparse cells as text, keyed by (row, column), both zero-based.
#[derive(Debug, Clone, Default)]
pub struct Sheet {
    pub name: String,
    pub cells: BTreeMap<(usize, usize), String>,
}

impl Sheet {
    pub fn get(&self, row: usize, col: usize) -> &str {
        self.cells
            .get(&(row, col))
            .map(String::as_str)
            .unwrap_or("")
    }
    pub fn rows(&self) -> usize {
        self.cells.keys().map(|k| k.0 + 1).max().unwrap_or(0)
    }
    pub fn cols(&self) -> usize {
        self.cells.keys().map(|k| k.1 + 1).max().unwrap_or(0)
    }
}

fn parse_sheet(name: &str, xml: &str, shared: &[String]) -> Result<Sheet, Error> {
    let mut sheet = Sheet {
        name: name.to_string(),
        cells: BTreeMap::new(),
    };
    let mut tags = Tags { s: xml, p: 0 };
    // Current cell: (row, col, type, content start).
    let mut cur: Option<(usize, usize, String, usize)> = None;
    while let Some((tag, after)) = tags.next() {
        let closing = tag.starts_with('/');
        match tag_name(tag) {
            "c" if !closing => {
                let r = attr(tag, "r").ok_or_else(|| Error("sheet: cell without r".into()))?;
                let (row, col) =
                    cell_ref(r).ok_or_else(|| Error(format!("sheet: bad reference {r}")))?;
                let t = attr(tag, "t").unwrap_or("n").to_string();
                if tag.ends_with('/') {
                    cur = None;
                } else {
                    cur = Some((row, col, t, after));
                }
            }
            "c" => {
                if let Some((row, col, t, start)) = cur.take() {
                    let body_end = after - tag.len() - 2;
                    let body = &xml[start..body_end];
                    let value = if t == "inlineStr" {
                        Some(text_runs(xml, start, body_end))
                    } else {
                        body.find("<v").and_then(|i| {
                            let open = body[i..].find('>')? + i + 1;
                            let close = body[open..].find("</")? + open;
                            Some(unescape(&body[open..close]))
                        })
                    };
                    if let Some(v) = value {
                        let v = if t == "s" {
                            let k: usize = v
                                .trim()
                                .parse()
                                .map_err(|_| Error(format!("sheet: bad shared index {v}")))?;
                            shared
                                .get(k)
                                .cloned()
                                .ok_or_else(|| Error("sheet: shared index out of range".into()))?
                        } else {
                            v
                        };
                        sheet.cells.insert((row, col), v);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(sheet)
}

/// Read every worksheet of a workbook, in workbook order.
pub fn read_workbook(bytes: Vec<u8>) -> Result<Vec<Sheet>, Error> {
    let zip = Archive::open(bytes)?;
    let shared = match zip.part("xl/sharedStrings.xml")? {
        Some(b) => shared_strings(&String::from_utf8_lossy(&b)),
        None => Vec::new(),
    };
    let wb = zip
        .part("xl/workbook.xml")?
        .ok_or_else(|| Error("xlsx: no workbook part".into()))?;
    let rels = zip
        .part("xl/_rels/workbook.xml.rels")?
        .ok_or_else(|| Error("xlsx: no workbook relationships".into()))?;
    let wb = String::from_utf8_lossy(&wb).into_owned();
    let rels = String::from_utf8_lossy(&rels).into_owned();
    let mut targets = BTreeMap::new();
    for (tag, _) in (Tags { s: &rels, p: 0 }) {
        if tag_name(tag) == "Relationship" {
            if let (Some(id), Some(t)) = (attr(tag, "Id"), attr(tag, "Target")) {
                targets.insert(id.to_string(), t.to_string());
            }
        }
    }
    let mut out = Vec::new();
    for (tag, _) in (Tags { s: &wb, p: 0 }) {
        if tag_name(tag) != "sheet" || tag.starts_with('/') {
            continue;
        }
        let name = unescape(attr(tag, "name").unwrap_or(""));
        let rid = attr(tag, "r:id").ok_or_else(|| Error("xlsx: sheet without r:id".into()))?;
        let target = targets
            .get(rid)
            .ok_or_else(|| Error(format!("xlsx: unresolved sheet {rid}")))?;
        let t = target.trim_start_matches('/');
        let path = if t.starts_with("xl/") {
            t.to_string()
        } else {
            format!("xl/{t}")
        };
        let xml = zip
            .part(&path)?
            .ok_or_else(|| Error(format!("xlsx: missing sheet part {path}")))?;
        out.push(parse_sheet(&name, &String::from_utf8_lossy(&xml), &shared)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_and_entities() {
        assert_eq!(cell_ref("A1"), Some((0, 0)));
        assert_eq!(cell_ref("AB12"), Some((11, 27)));
        assert_eq!(cell_ref("1A"), None);
        assert_eq!(
            unescape("a &amp; b &lt;c&gt; &#181;m &#xB5;"),
            "a & b <c> µm µ"
        );
        assert_eq!(attr(r#"c r="B2" t="s""#, "t"), Some("s"));
        assert_eq!(attr(r#"c r="B2" s="3""#, "t"), None);
    }

    #[test]
    fn shared_strings_and_cells() {
        let sst = r#"<sst><si><t>pr1</t></si><si><r><t>cor</t></r><r><t xml:space="preserve">-ass</t></r></si><si/></sst>"#;
        let shared = shared_strings(sst);
        assert_eq!(shared, vec!["pr1", "cor-ass", ""]);
        let xml = r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>0.12</v></c><c r="C1" t="inlineStr"><is><t>x &amp; y</t></is></c><c r="D1"/></row></sheetData></worksheet>"#;
        let s = parse_sheet("S", xml, &shared).unwrap();
        assert_eq!(s.get(0, 0), "pr1");
        assert_eq!(s.get(0, 1), "0.12");
        assert_eq!(s.get(0, 2), "x & y");
        assert_eq!(s.get(0, 3), "");
        assert_eq!((s.rows(), s.cols()), (1, 3));
    }

    #[test]
    fn rejects_truncated_archives() {
        assert!(Archive::open(vec![0; 10]).is_err());
        assert!(Archive::open(vec![0; 100]).is_err());
    }
}
