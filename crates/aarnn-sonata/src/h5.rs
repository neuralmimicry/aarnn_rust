// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Lossless, typed HDF5 capture and writing.
//!
//! Every dataset and attribute keeps its HDF5 datatype ([`Dtype`]) and its
//! values in a typed column ([`Values`]): an `int16` column stays `int16`, a
//! `float32` column stays `float32` (NaN included), strings stay strings. A
//! captured tree ([`H5Group`]) is serialisable (it travels inside AARNN
//! snapshots) and is written back with the pure-Rust `hdf5-writer`, so a
//! SONATA file read here and exported again holds the same data.
//!
//! Reads are row-selective: [`read_rows`] fetches only the requested ranges
//! of the first dimension through hyperslab reads, so a subset of a large
//! edge file is read without loading the file.

use std::ops::Range;

use anyhow::{Context, Result, bail};
use hdf5_core::{
    ByteOrder, Datatype, EnumMember as CoreEnumMember, StringEncoding, StringPadding, StringSize,
    VarLenKind,
};
use hdf5_reader::group::Group;
use hdf5_reader::{Attribute, Dataset, SliceInfo, SliceInfoElem};
use serde::{Deserialize, Serialize};

// ------------------------------------------------------------------ dtype

/// String padding of a fixed-length string datatype.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrPad {
    NullTerminate,
    NullPad,
    SpacePad,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnumMember {
    pub name: String,
    pub value: i64,
}

/// The HDF5 datatype of a captured dataset or attribute.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "class", rename_all = "snake_case")]
pub enum Dtype {
    Int {
        size: u8,
        signed: bool,
        #[serde(default, skip_serializing_if = "is_false")]
        big_endian: bool,
    },
    Float {
        size: u8,
        #[serde(default, skip_serializing_if = "is_false")]
        big_endian: bool,
    },
    /// `size` is the fixed length in bytes (0 for variable length).
    Str {
        vlen: bool,
        size: u32,
        utf8: bool,
        pad: StrPad,
    },
    /// Enumeration over an integer base (h5py writes booleans this way).
    Enum {
        base: Box<Dtype>,
        members: Vec<EnumMember>,
    },
    /// Any other class (compound, array, reference, bitfield, opaque,
    /// variable-length sequence): the raw element bytes are kept with the
    /// datatype's description; SONATA does not define such columns.
    Other { description: String, size: u32 },
}

fn is_false(b: &bool) -> bool {
    !*b
}

impl Dtype {
    pub fn from_hdf5(dt: &Datatype) -> Self {
        match dt {
            Datatype::FixedPoint {
                size,
                signed,
                byte_order,
            } => Dtype::Int {
                size: *size,
                signed: *signed,
                big_endian: matches!(byte_order, ByteOrder::BigEndian),
            },
            Datatype::FloatingPoint { size, byte_order } => Dtype::Float {
                size: *size,
                big_endian: matches!(byte_order, ByteOrder::BigEndian),
            },
            Datatype::String {
                size,
                encoding,
                padding,
            } => Dtype::Str {
                vlen: matches!(size, StringSize::Variable),
                size: match size {
                    StringSize::Fixed(n) => *n,
                    StringSize::Variable => 0,
                },
                utf8: matches!(encoding, StringEncoding::Utf8),
                pad: pad_from(*padding),
            },
            Datatype::VarLen {
                base,
                kind: VarLenKind::String,
                encoding,
                padding,
            } if base.is_vlen_string_base() => Dtype::Str {
                vlen: true,
                size: 0,
                utf8: matches!(encoding, StringEncoding::Utf8),
                pad: pad_from(*padding),
            },
            Datatype::Enum { base, members } => Dtype::Enum {
                base: Box::new(Dtype::from_hdf5(base)),
                members: members
                    .iter()
                    .map(|m| EnumMember {
                        name: m.name.clone(),
                        value: le_int(&m.value, base),
                    })
                    .collect(),
            },
            other => Dtype::Other {
                description: format!("{other:?}"),
                size: 0,
            },
        }
    }

    /// The HDF5 datatype to write (strings are handled by the caller).
    pub fn to_hdf5(&self) -> Result<Datatype> {
        Ok(match self {
            Dtype::Int {
                size,
                signed,
                big_endian,
            } => Datatype::FixedPoint {
                size: *size,
                signed: *signed,
                byte_order: order(*big_endian),
            },
            Dtype::Float { size, big_endian } => Datatype::FloatingPoint {
                size: *size,
                byte_order: order(*big_endian),
            },
            Dtype::Str {
                vlen: false,
                size,
                utf8,
                pad,
            } => Datatype::String {
                size: StringSize::Fixed(*size),
                encoding: if *utf8 {
                    StringEncoding::Utf8
                } else {
                    StringEncoding::Ascii
                },
                padding: match pad {
                    StrPad::NullTerminate => StringPadding::NullTerminate,
                    StrPad::NullPad => StringPadding::NullPad,
                    StrPad::SpacePad => StringPadding::SpacePad,
                },
            },
            Dtype::Enum { base, members } => {
                let base_dt = base.to_hdf5()?;
                let size = match **base {
                    Dtype::Int { size, .. } => size as usize,
                    _ => bail!("enum over a non-integer base"),
                };
                Datatype::Enum {
                    base: Box::new(base_dt),
                    members: members
                        .iter()
                        .map(|m| CoreEnumMember {
                            name: m.name.clone(),
                            value: m.value.to_le_bytes()[..size].to_vec(),
                        })
                        .collect(),
                }
            }
            Dtype::Str { vlen: true, .. } => bail!("variable-length strings are written by value"),
            Dtype::Other { description, .. } => {
                bail!("cannot write datatype {description}")
            }
        })
    }

    pub fn is_string(&self) -> bool {
        matches!(self, Dtype::Str { .. })
    }

    /// A short name for reports (`int16`, `float32`, `vlen-utf8`, ...).
    pub fn short(&self) -> String {
        match self {
            Dtype::Int { size, signed, .. } => {
                format!("{}int{}", if *signed { "" } else { "u" }, *size as u32 * 8)
            }
            Dtype::Float { size, .. } => format!("float{}", *size as u32 * 8),
            Dtype::Str { vlen, size, .. } => {
                if *vlen {
                    "string".into()
                } else {
                    format!("string[{size}]")
                }
            }
            Dtype::Enum { base, .. } => format!("enum<{}>", base.short()),
            Dtype::Other { description, .. } => description.clone(),
        }
    }
}

fn pad_from(p: StringPadding) -> StrPad {
    match p {
        StringPadding::NullTerminate => StrPad::NullTerminate,
        StringPadding::NullPad => StrPad::NullPad,
        StringPadding::SpacePad => StrPad::SpacePad,
    }
}

fn order(big: bool) -> ByteOrder {
    if big {
        ByteOrder::BigEndian
    } else {
        ByteOrder::LittleEndian
    }
}

fn le_int(bytes: &[u8], base: &Datatype) -> i64 {
    let (signed, big) = match base {
        Datatype::FixedPoint {
            signed, byte_order, ..
        } => (*signed, matches!(byte_order, ByteOrder::BigEndian)),
        _ => (true, false),
    };
    let mut b = bytes.to_vec();
    if big {
        b.reverse();
    }
    let mut v: i64 = 0;
    for (i, x) in b.iter().enumerate().take(8) {
        v |= (*x as i64) << (8 * i);
    }
    if signed && !b.is_empty() && b.len() < 8 && (b[b.len() - 1] & 0x80) != 0 {
        v |= -1i64 << (8 * b.len());
    }
    v
}

// ------------------------------------------------------------------ values

/// A typed column. Numbers are serialised as base64 of their little-endian
/// bytes, so every value (NaN payloads and -0.0 included) survives any JSON
/// parser bit for bit; arrays of JSON numbers (and "NaN"/"inf" strings) are
/// accepted on input.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "t", content = "v", rename_all = "snake_case")]
pub enum Values {
    I8(#[serde(with = "le64")] Vec<i8>),
    I16(#[serde(with = "le64")] Vec<i16>),
    I32(#[serde(with = "le64")] Vec<i32>),
    I64(#[serde(with = "le64")] Vec<i64>),
    U8(#[serde(with = "le64")] Vec<u8>),
    U16(#[serde(with = "le64")] Vec<u16>),
    U32(#[serde(with = "le64")] Vec<u32>),
    U64(#[serde(with = "le64")] Vec<u64>),
    F32(#[serde(with = "le64")] Vec<f32>),
    F64(#[serde(with = "le64")] Vec<f64>),
    Str(Vec<String>),
    /// Raw element bytes (hex) of an [`Dtype::Other`] column.
    Raw {
        elem: usize,
        hex: String,
    },
}

/// Fixed-size little-endian numbers.
pub trait LeNum: Copy + Sized {
    const N: usize;
    fn put(&self, out: &mut Vec<u8>);
    fn get(b: &[u8]) -> Self;
    fn from_json(v: &serde_json::Value) -> Option<Self>;
}

macro_rules! le_int {
    ($($t:ty),*) => {$(
        impl LeNum for $t {
            const N: usize = std::mem::size_of::<$t>();
            fn put(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn get(b: &[u8]) -> Self {
                <$t>::from_le_bytes(b.try_into().expect("element size"))
            }
            fn from_json(v: &serde_json::Value) -> Option<Self> {
                v.as_i64()
                    .and_then(|x| <$t>::try_from(x).ok())
                    .or_else(|| v.as_u64().and_then(|x| <$t>::try_from(x).ok()))
            }
        }
    )*};
}
le_int!(i8, i16, i32, i64, u8, u16, u32, u64);

macro_rules! le_float {
    ($($t:ty),*) => {$(
        impl LeNum for $t {
            const N: usize = std::mem::size_of::<$t>();
            fn put(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn get(b: &[u8]) -> Self {
                <$t>::from_le_bytes(b.try_into().expect("element size"))
            }
            fn from_json(v: &serde_json::Value) -> Option<Self> {
                match v {
                    serde_json::Value::Number(n) => n.as_f64().map(|x| x as $t),
                    serde_json::Value::String(s) => parse_nonfinite(s).map(|x| x as $t),
                    _ => None,
                }
            }
        }
    )*};
}
le_float!(f32, f64);

mod le64 {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    use super::LeNum;

    pub fn serialize<T: LeNum, S: Serializer>(v: &[T], s: S) -> Result<S::Ok, S::Error> {
        let mut out = Vec::with_capacity(v.len() * T::N);
        for x in v {
            x.put(&mut out);
        }
        s.serialize_str(&STANDARD.encode(out))
    }

    pub fn deserialize<'de, T: LeNum, D: Deserializer<'de>>(d: D) -> Result<Vec<T>, D::Error> {
        match serde_json::Value::deserialize(d)? {
            serde_json::Value::String(s) => {
                let b = STANDARD.decode(s.as_bytes()).map_err(D::Error::custom)?;
                if b.len() % T::N != 0 {
                    return Err(D::Error::custom("column bytes are not whole elements"));
                }
                Ok(b.chunks_exact(T::N).map(T::get).collect())
            }
            serde_json::Value::Array(a) => a
                .iter()
                .map(|x| T::from_json(x).ok_or_else(|| D::Error::custom(format!("bad value {x}"))))
                .collect(),
            other => Err(D::Error::custom(format!("expected a column, got {other}"))),
        }
    }
}

macro_rules! each_numeric {
    ($v:expr, $x:ident => $e:expr, $s:ident => $se:expr, $r:pat => $re:expr) => {
        match $v {
            Values::I8($x) => $e,
            Values::I16($x) => $e,
            Values::I32($x) => $e,
            Values::I64($x) => $e,
            Values::U8($x) => $e,
            Values::U16($x) => $e,
            Values::U32($x) => $e,
            Values::U64($x) => $e,
            Values::F32($x) => $e,
            Values::F64($x) => $e,
            Values::Str($s) => $se,
            $r => $re,
        }
    };
}

impl PartialEq for Values {
    /// Element-wise equality; NaN equals NaN (a stored NaN must survive).
    fn eq(&self, other: &Self) -> bool {
        fn feq32(a: &[f32], b: &[f32]) -> bool {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()))
        }
        fn feq64(a: &[f64], b: &[f64]) -> bool {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(x, y)| x.to_bits() == y.to_bits() || (x.is_nan() && y.is_nan()))
        }
        match (self, other) {
            (Values::I8(a), Values::I8(b)) => a == b,
            (Values::I16(a), Values::I16(b)) => a == b,
            (Values::I32(a), Values::I32(b)) => a == b,
            (Values::I64(a), Values::I64(b)) => a == b,
            (Values::U8(a), Values::U8(b)) => a == b,
            (Values::U16(a), Values::U16(b)) => a == b,
            (Values::U32(a), Values::U32(b)) => a == b,
            (Values::U64(a), Values::U64(b)) => a == b,
            (Values::F32(a), Values::F32(b)) => feq32(a, b),
            (Values::F64(a), Values::F64(b)) => feq64(a, b),
            (Values::Str(a), Values::Str(b)) => a == b,
            (Values::Raw { elem: e1, hex: h1 }, Values::Raw { elem: e2, hex: h2 }) => {
                e1 == e2 && h1 == h2
            }
            _ => false,
        }
    }
}

impl Values {
    pub fn len(&self) -> usize {
        each_numeric!(self, x => x.len(), s => s.len(), Values::Raw { elem, hex } => {
            if *elem == 0 { 0 } else { hex.len() / 2 / elem }
        })
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Numeric value at `i` as f64 (None for strings and raw columns).
    pub fn f64_at(&self, i: usize) -> Option<f64> {
        match self {
            Values::I8(v) => v.get(i).map(|x| *x as f64),
            Values::I16(v) => v.get(i).map(|x| *x as f64),
            Values::I32(v) => v.get(i).map(|x| *x as f64),
            Values::I64(v) => v.get(i).map(|x| *x as f64),
            Values::U8(v) => v.get(i).map(|x| *x as f64),
            Values::U16(v) => v.get(i).map(|x| *x as f64),
            Values::U32(v) => v.get(i).map(|x| *x as f64),
            Values::U64(v) => v.get(i).map(|x| *x as f64),
            Values::F32(v) => v.get(i).map(|x| *x as f64),
            Values::F64(v) => v.get(i).copied(),
            _ => None,
        }
    }

    /// Integer value at `i` (floats are truncated only when integral).
    pub fn i64_at(&self, i: usize) -> Option<i64> {
        match self {
            Values::I8(v) => v.get(i).map(|x| *x as i64),
            Values::I16(v) => v.get(i).map(|x| *x as i64),
            Values::I32(v) => v.get(i).map(|x| *x as i64),
            Values::I64(v) => v.get(i).copied(),
            Values::U8(v) => v.get(i).map(|x| *x as i64),
            Values::U16(v) => v.get(i).map(|x| *x as i64),
            Values::U32(v) => v.get(i).map(|x| *x as i64),
            Values::U64(v) => v.get(i).map(|x| *x as i64),
            Values::F32(v) => v.get(i).filter(|x| x.fract() == 0.0).map(|x| *x as i64),
            Values::F64(v) => v.get(i).filter(|x| x.fract() == 0.0).map(|x| *x as i64),
            _ => None,
        }
    }

    pub fn str_at(&self, i: usize) -> Option<&str> {
        match self {
            Values::Str(v) => v.get(i).map(String::as_str),
            _ => None,
        }
    }

    /// The value at `i` as a display string (numbers in shortest form).
    pub fn display_at(&self, i: usize) -> Option<String> {
        match self {
            Values::Str(v) => v.get(i).cloned(),
            Values::F32(v) => v.get(i).map(|x| x.to_string()),
            Values::F64(v) => v.get(i).map(|x| x.to_string()),
            Values::Raw { .. } => None,
            _ => self
                .i64_at(i)
                .map(|x| x.to_string())
                .or_else(|| match self {
                    Values::U64(v) => v.get(i).map(|x| x.to_string()),
                    _ => None,
                }),
        }
    }

    /// Rows `idx` (in the given order) of a column whose elements are
    /// `inner` values wide (multi-dimensional datasets gather along dim 0).
    pub fn gather(&self, idx: &[usize], inner: usize) -> Values {
        fn g<T: Clone>(v: &[T], idx: &[usize], inner: usize) -> Vec<T> {
            let mut out = Vec::with_capacity(idx.len() * inner);
            for &i in idx {
                out.extend_from_slice(&v[i * inner..(i + 1) * inner]);
            }
            out
        }
        match self {
            Values::I8(v) => Values::I8(g(v, idx, inner)),
            Values::I16(v) => Values::I16(g(v, idx, inner)),
            Values::I32(v) => Values::I32(g(v, idx, inner)),
            Values::I64(v) => Values::I64(g(v, idx, inner)),
            Values::U8(v) => Values::U8(g(v, idx, inner)),
            Values::U16(v) => Values::U16(g(v, idx, inner)),
            Values::U32(v) => Values::U32(g(v, idx, inner)),
            Values::U64(v) => Values::U64(g(v, idx, inner)),
            Values::F32(v) => Values::F32(g(v, idx, inner)),
            Values::F64(v) => Values::F64(g(v, idx, inner)),
            Values::Str(v) => Values::Str(g(v, idx, inner)),
            Values::Raw { elem, hex } => {
                let bytes = hex::decode(hex).unwrap_or_default();
                let w = elem * inner;
                let mut out = Vec::with_capacity(idx.len() * w);
                for &i in idx {
                    out.extend_from_slice(&bytes[i * w..(i + 1) * w]);
                }
                Values::Raw {
                    elem: *elem,
                    hex: hex::encode(out),
                }
            }
        }
    }

    /// Append another column of the same type.
    pub fn extend(&mut self, other: Values) -> Result<()> {
        match (self, other) {
            (Values::I8(a), Values::I8(b)) => a.extend(b),
            (Values::I16(a), Values::I16(b)) => a.extend(b),
            (Values::I32(a), Values::I32(b)) => a.extend(b),
            (Values::I64(a), Values::I64(b)) => a.extend(b),
            (Values::U8(a), Values::U8(b)) => a.extend(b),
            (Values::U16(a), Values::U16(b)) => a.extend(b),
            (Values::U32(a), Values::U32(b)) => a.extend(b),
            (Values::U64(a), Values::U64(b)) => a.extend(b),
            (Values::F32(a), Values::F32(b)) => a.extend(b),
            (Values::F64(a), Values::F64(b)) => a.extend(b),
            (Values::Str(a), Values::Str(b)) => a.extend(b),
            (Values::Raw { elem: e1, hex: h1 }, Values::Raw { elem: e2, hex: h2 }) if *e1 == e2 => {
                h1.push_str(&h2)
            }
            _ => bail!("column type mismatch on extend"),
        }
        Ok(())
    }

    /// An empty column of the same type.
    pub fn empty_like(&self) -> Values {
        match self {
            Values::I8(_) => Values::I8(vec![]),
            Values::I16(_) => Values::I16(vec![]),
            Values::I32(_) => Values::I32(vec![]),
            Values::I64(_) => Values::I64(vec![]),
            Values::U8(_) => Values::U8(vec![]),
            Values::U16(_) => Values::U16(vec![]),
            Values::U32(_) => Values::U32(vec![]),
            Values::U64(_) => Values::U64(vec![]),
            Values::F32(_) => Values::F32(vec![]),
            Values::F64(_) => Values::F64(vec![]),
            Values::Str(_) => Values::Str(vec![]),
            Values::Raw { elem, .. } => Values::Raw {
                elem: *elem,
                hex: String::new(),
            },
        }
    }

    /// Little-endian bytes of a numeric column for writing.
    fn le_bytes(&self, big_endian: bool) -> Result<Vec<u8>> {
        macro_rules! bytes {
            ($v:expr) => {{
                let mut out = Vec::with_capacity($v.len() * std::mem::size_of_val(&$v[0..0]));
                for x in $v {
                    if big_endian {
                        out.extend_from_slice(&x.to_be_bytes());
                    } else {
                        out.extend_from_slice(&x.to_le_bytes());
                    }
                }
                out
            }};
        }
        Ok(match self {
            Values::I8(v) => bytes!(v),
            Values::I16(v) => bytes!(v),
            Values::I32(v) => bytes!(v),
            Values::I64(v) => bytes!(v),
            Values::U8(v) => bytes!(v),
            Values::U16(v) => bytes!(v),
            Values::U32(v) => bytes!(v),
            Values::U64(v) => bytes!(v),
            Values::F32(v) => bytes!(v),
            Values::F64(v) => bytes!(v),
            Values::Raw { hex, .. } => hex::decode(hex)?,
            Values::Str(_) => bail!("strings have no numeric bytes"),
        })
    }
}

#[allow(dead_code)]
fn nonfinite(x: f64) -> &'static str {
    if x.is_nan() {
        "NaN"
    } else if x > 0.0 {
        "inf"
    } else {
        "-inf"
    }
}

fn parse_nonfinite(s: &str) -> Option<f64> {
    match s {
        "NaN" | "nan" => Some(f64::NAN),
        "inf" | "Infinity" => Some(f64::INFINITY),
        "-inf" | "-Infinity" => Some(f64::NEG_INFINITY),
        _ => s.parse().ok(),
    }
}

// ------------------------------------------------------------------ tree

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct H5Attr {
    pub name: String,
    pub dtype: Dtype,
    /// Empty for a scalar.
    pub shape: Vec<u64>,
    pub values: Values,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct H5Dataset {
    pub name: String,
    pub dtype: Dtype,
    pub shape: Vec<u64>,
    /// Chunk shape of a chunked dataset (layout only, not data).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunks: Option<Vec<u64>>,
    /// Whether the first dimension was unlimited (resizable).
    #[serde(default, skip_serializing_if = "is_false")]
    pub resizable: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<H5Attr>,
    pub values: Values,
}

impl H5Dataset {
    /// Elements per row (product of the dimensions after the first).
    pub fn inner(&self) -> usize {
        self.shape.iter().skip(1).product::<u64>().max(1) as usize
    }

    pub fn rows(&self) -> usize {
        self.shape.first().copied().unwrap_or(1) as usize
    }

    pub fn attr(&self, name: &str) -> Option<&H5Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct H5Group {
    pub name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attrs: Vec<H5Attr>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<H5Group>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub datasets: Vec<H5Dataset>,
}

impl H5Group {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Default::default()
        }
    }

    pub fn group(&self, name: &str) -> Option<&H5Group> {
        self.groups.iter().find(|g| g.name == name)
    }

    pub fn group_mut(&mut self, name: &str) -> Option<&mut H5Group> {
        self.groups.iter_mut().find(|g| g.name == name)
    }

    pub fn dataset(&self, name: &str) -> Option<&H5Dataset> {
        self.datasets.iter().find(|d| d.name == name)
    }

    pub fn attr(&self, name: &str) -> Option<&H5Attr> {
        self.attrs.iter().find(|a| a.name == name)
    }

    /// Resolve a `/`-separated path to a group.
    pub fn path(&self, path: &str) -> Option<&H5Group> {
        let mut g = self;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            g = g.group(part)?;
        }
        Some(g)
    }

    /// The group at `path`, created as needed.
    pub fn path_mut(&mut self, path: &str) -> &mut H5Group {
        let mut g = self;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let i = match g.groups.iter().position(|c| c.name == part) {
                Some(i) => i,
                None => {
                    g.groups.push(H5Group::new(part));
                    g.groups.len() - 1
                }
            };
            g = &mut g.groups[i];
        }
        g
    }

    /// Element count over all datasets (for reports).
    pub fn value_count(&self) -> usize {
        self.datasets.iter().map(|d| d.values.len()).sum::<usize>()
            + self.groups.iter().map(H5Group::value_count).sum::<usize>()
    }
}

// ------------------------------------------------------------------ reading

/// Capture an attribute losslessly.
pub fn capture_attr(a: &Attribute) -> H5Attr {
    let dtype = Dtype::from_hdf5(&a.datatype);
    let n = a.num_elements().unwrap_or(0) as usize;
    let values = match &dtype {
        Dtype::Str { .. } => {
            let strings = a
                .decoded_strings
                .clone()
                .or_else(|| a.read_strings().ok())
                .or_else(|| a.read_string().ok().map(|s| vec![s]))
                .unwrap_or_default();
            Values::Str(strings)
        }
        Dtype::Int { .. } | Dtype::Float { .. } | Dtype::Enum { .. } => {
            decode_numeric(&a.raw_data, &dtype, n).unwrap_or_else(|_| Values::Raw {
                elem: if n > 0 { a.raw_data.len() / n } else { 0 },
                hex: hex::encode(&a.raw_data),
            })
        }
        Dtype::Other { .. } => Values::Raw {
            elem: if n > 0 { a.raw_data.len() / n } else { 0 },
            hex: hex::encode(&a.raw_data),
        },
    };
    H5Attr {
        name: a.name.clone(),
        dtype,
        shape: a.shape.clone(),
        values,
    }
}

/// Decode `n` elements of a numeric (or enum) dtype from raw bytes.
pub fn decode_numeric(raw: &[u8], dtype: &Dtype, n: usize) -> Result<Values> {
    let (base, big) = match dtype {
        Dtype::Enum { base, .. } => match **base {
            Dtype::Int { big_endian, .. } => (base.as_ref().clone(), big_endian),
            _ => bail!("enum base"),
        },
        Dtype::Int { big_endian, .. } | Dtype::Float { big_endian, .. } => {
            (dtype.clone(), *big_endian)
        }
        _ => bail!("not numeric"),
    };
    macro_rules! dec {
        ($t:ty, $w:expr, $var:ident) => {{
            if raw.len() < n * $w {
                bail!("short numeric payload");
            }
            let mut v = Vec::with_capacity(n);
            for i in 0..n {
                let mut b = [0u8; $w];
                b.copy_from_slice(&raw[i * $w..(i + 1) * $w]);
                v.push(if big {
                    <$t>::from_be_bytes(b)
                } else {
                    <$t>::from_le_bytes(b)
                });
            }
            Values::$var(v)
        }};
    }
    Ok(match base {
        Dtype::Int {
            size: 1,
            signed: true,
            ..
        } => dec!(i8, 1, I8),
        Dtype::Int {
            size: 2,
            signed: true,
            ..
        } => dec!(i16, 2, I16),
        Dtype::Int {
            size: 4,
            signed: true,
            ..
        } => dec!(i32, 4, I32),
        Dtype::Int {
            size: 8,
            signed: true,
            ..
        } => dec!(i64, 8, I64),
        Dtype::Int {
            size: 1,
            signed: false,
            ..
        } => dec!(u8, 1, U8),
        Dtype::Int {
            size: 2,
            signed: false,
            ..
        } => dec!(u16, 2, U16),
        Dtype::Int {
            size: 4,
            signed: false,
            ..
        } => dec!(u32, 4, U32),
        Dtype::Int {
            size: 8,
            signed: false,
            ..
        } => dec!(u64, 8, U64),
        Dtype::Float { size: 4, .. } => dec!(f32, 4, F32),
        Dtype::Float { size: 8, .. } => dec!(f64, 8, F64),
        other => bail!("unsupported numeric dtype {other:?}"),
    })
}

/// Merge sorted row indices into contiguous ranges.
pub fn ranges_of(sorted: &[u64]) -> Vec<Range<u64>> {
    let mut out: Vec<Range<u64>> = Vec::new();
    for &r in sorted {
        match out.last_mut() {
            Some(last) if last.end == r => last.end = r + 1,
            _ => out.push(r..r + 1),
        }
    }
    out
}

fn slice_info(ds: &Dataset, r: &Range<u64>) -> SliceInfo {
    let mut selections = vec![SliceInfoElem::Slice {
        start: r.start,
        end: r.end,
        step: 1,
    }];
    for &d in ds.shape().iter().skip(1) {
        selections.push(SliceInfoElem::Slice {
            start: 0,
            end: d,
            step: 1,
        });
    }
    SliceInfo { selections }
}

/// Read a dataset: all of it (`rows = None`), or the given ranges of its
/// first dimension (sorted, non-overlapping), concatenated in order.
pub fn read_rows(ds: &Dataset, rows: Option<&[Range<u64>]>) -> Result<(Dtype, Values)> {
    let dtype = Dtype::from_hdf5(ds.dtype());
    let shape = ds.shape().to_vec();
    let inner: usize = shape.iter().skip(1).product::<u64>().max(1) as usize;
    let total_rows = shape.first().copied().unwrap_or(1);
    let whole = match rows {
        None => true,
        Some(r) => r.len() == 1 && r[0].start == 0 && r[0].end == total_rows,
    };
    macro_rules! num {
        ($t:ty, $var:ident) => {{
            if whole || shape.is_empty() {
                let a = ds
                    .read_array::<$t>()
                    .with_context(|| format!("read {}", ds.name()))?;
                Values::$var(a.into_iter().collect())
            } else {
                let mut v: Vec<$t> = Vec::new();
                for r in rows.unwrap_or(&[]) {
                    if r.start >= r.end {
                        continue;
                    }
                    let a = ds
                        .read_slice::<$t>(&slice_info(ds, r))
                        .with_context(|| format!("read {}[{:?}]", ds.name(), r))?;
                    v.extend(a.into_iter());
                }
                Values::$var(v)
            }
        }};
    }
    let values = match &dtype {
        Dtype::Int {
            size: 1,
            signed: true,
            ..
        } => num!(i8, I8),
        Dtype::Int {
            size: 2,
            signed: true,
            ..
        } => num!(i16, I16),
        Dtype::Int {
            size: 4,
            signed: true,
            ..
        } => num!(i32, I32),
        Dtype::Int {
            size: 8,
            signed: true,
            ..
        } => num!(i64, I64),
        Dtype::Int {
            size: 1,
            signed: false,
            ..
        } => num!(u8, U8),
        Dtype::Int {
            size: 2,
            signed: false,
            ..
        } => num!(u16, U16),
        Dtype::Int {
            size: 4,
            signed: false,
            ..
        } => num!(u32, U32),
        Dtype::Int {
            size: 8,
            signed: false,
            ..
        } => num!(u64, U64),
        Dtype::Float { size: 4, .. } => num!(f32, F32),
        Dtype::Float { size: 8, .. } => num!(f64, F64),
        Dtype::Str { .. } => {
            // String columns are read whole (SONATA node string columns are
            // usually `@library` enumerations; edge files carry none).
            let all = Values::Str(
                ds.read_strings()
                    .with_context(|| format!("read strings {}", ds.name()))?,
            );
            if whole {
                all
            } else {
                all.gather(&expand(rows.unwrap_or(&[])), inner)
            }
        }
        _ => {
            let raw = ds
                .read_raw_bytes()
                .with_context(|| format!("read raw {}", ds.name()))?;
            let n = (total_rows as usize) * inner;
            let elem = if n > 0 { raw.len() / n } else { 0 };
            let all = if matches!(dtype, Dtype::Enum { .. }) {
                decode_numeric(&raw, &dtype, n).unwrap_or(Values::Raw {
                    elem,
                    hex: hex::encode(&raw),
                })
            } else {
                Values::Raw {
                    elem,
                    hex: hex::encode(&raw),
                }
            };
            if whole {
                all
            } else {
                all.gather(&expand(rows.unwrap_or(&[])), inner)
            }
        }
    };
    Ok((dtype, values))
}

fn expand(ranges: &[Range<u64>]) -> Vec<usize> {
    ranges
        .iter()
        .flat_map(|r| (r.start as usize)..(r.end as usize))
        .collect()
}

/// Capture a dataset (whole or the given rows) with its attributes.
pub fn capture_dataset(ds: &Dataset, rows: Option<&[Range<u64>]>) -> Result<H5Dataset> {
    let (dtype, values) = read_rows(ds, rows)?;
    let mut shape = ds.shape().to_vec();
    if let (Some(r), Some(first)) = (rows, shape.first_mut()) {
        *first = r.iter().map(|x| x.end.saturating_sub(x.start)).sum();
    }
    let resizable = ds
        .max_dims()
        .and_then(|m| m.first().copied())
        .is_some_and(|d| d == hdf5_core::UNLIMITED);
    Ok(H5Dataset {
        name: ds.name().rsplit('/').next().unwrap_or("").to_string(),
        dtype,
        shape,
        chunks: ds.chunks().map(|c| c.into_iter().map(u64::from).collect()),
        resizable,
        attrs: ds.attributes().iter().map(capture_attr).collect(),
        values,
    })
}

/// Capture a whole group recursively.
pub fn capture_group(g: &Group, name: &str) -> Result<H5Group> {
    let mut out = H5Group::new(name);
    out.attrs = g
        .attributes()
        .map_err(crate::error::h5)?
        .iter()
        .map(capture_attr)
        .collect();
    let (groups, datasets) = g.members().map_err(crate::error::h5)?;
    for d in &datasets {
        out.datasets.push(capture_dataset(d, None)?);
    }
    for sub in &groups {
        let n = sub.name().rsplit('/').next().unwrap_or("").to_string();
        out.groups.push(capture_group(sub, &n)?);
    }
    sort_group(&mut out);
    Ok(out)
}

/// Canonical member order (by name), so captures compare equal.
pub fn sort_group(g: &mut H5Group) {
    g.attrs.sort_by(|a, b| a.name.cmp(&b.name));
    g.datasets.sort_by(|a, b| a.name.cmp(&b.name));
    for d in &mut g.datasets {
        d.attrs.sort_by(|a, b| a.name.cmp(&b.name));
    }
    g.groups.sort_by(|a, b| a.name.cmp(&b.name));
    for c in &mut g.groups {
        sort_group(c);
    }
}

// ------------------------------------------------------------------ writing

fn attr_builder(a: &H5Attr) -> Result<hdf5_writer::AttributeBuilder> {
    use hdf5_writer::AttributeBuilder;
    Ok(match (&a.dtype, &a.values) {
        (Dtype::Str { vlen: true, .. }, Values::Str(s)) => {
            // hdf5-writer writes variable-length string attributes as 1-D;
            // a scalar one becomes a one-element vector (same value).
            AttributeBuilder::vlen_strings(a.name.clone(), s)?
        }
        (Dtype::Str { vlen: false, .. }, Values::Str(s)) => {
            let dt = a.dtype.to_hdf5()?;
            let size = match a.dtype {
                Dtype::Str { size, .. } => size as usize,
                _ => 0,
            };
            AttributeBuilder::new(a.name.clone(), dt, a.shape.clone(), fixed_bytes(s, size))
        }
        (dt, v) => {
            let big = matches!(
                dt,
                Dtype::Int {
                    big_endian: true,
                    ..
                } | Dtype::Float {
                    big_endian: true,
                    ..
                }
            );
            AttributeBuilder::new(
                a.name.clone(),
                dt.to_hdf5()?,
                a.shape.clone(),
                v.le_bytes(big)?,
            )
        }
    })
}

fn fixed_bytes(s: &[String], size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * size);
    for x in s {
        let b = x.as_bytes();
        let n = b.len().min(size);
        out.extend_from_slice(&b[..n]);
        out.extend(std::iter::repeat_n(0u8, size - n));
    }
    out
}

fn dataset_builder(path: &str, d: &H5Dataset) -> Result<hdf5_writer::DatasetBuilder> {
    use hdf5_writer::DatasetBuilder;
    let mut b = match (&d.dtype, &d.values) {
        (Dtype::Str { vlen: true, .. }, Values::Str(s)) => {
            DatasetBuilder::vlen_string_data(path.to_string(), d.shape.clone(), s)?
        }
        (
            Dtype::Str {
                vlen: false, size, ..
            },
            Values::Str(s),
        ) => DatasetBuilder::new(path.to_string(), d.dtype.to_hdf5()?, d.shape.clone())
            .raw_data(fixed_bytes(s, *size as usize)),
        (dt, v) => {
            let big = matches!(
                dt,
                Dtype::Int {
                    big_endian: true,
                    ..
                } | Dtype::Float {
                    big_endian: true,
                    ..
                }
            );
            let mut b = DatasetBuilder::new(path.to_string(), dt.to_hdf5()?, d.shape.clone())
                .raw_data(v.le_bytes(big)?);
            if d.resizable && !d.shape.is_empty() {
                let mut max = d.shape.clone();
                max[0] = hdf5_core::UNLIMITED;
                let chunks = d.chunks.clone().unwrap_or_else(|| {
                    let mut c = d.shape.clone();
                    c[0] = c[0].clamp(1, 65_536);
                    c
                });
                b = b.max_shape(max).chunked(chunks);
            }
            b
        }
    };
    for a in &d.attrs {
        b = b.attribute(attr_builder(a)?);
    }
    Ok(b)
}

fn add_group(
    mut b: hdf5_writer::Hdf5Builder,
    g: &H5Group,
    prefix: &str,
) -> Result<hdf5_writer::Hdf5Builder> {
    for a in &g.attrs {
        if prefix.is_empty() {
            b = b.attribute(attr_builder(a)?);
        } else {
            b = b.group_attribute(prefix.to_string(), attr_builder(a)?);
        }
    }
    for d in &g.datasets {
        let p = if prefix.is_empty() {
            d.name.clone()
        } else {
            format!("{prefix}/{}", d.name)
        };
        b = b.dataset(dataset_builder(&p, d).with_context(|| format!("dataset {p}"))?);
    }
    for c in &g.groups {
        let p = if prefix.is_empty() {
            c.name.clone()
        } else {
            format!("{prefix}/{}", c.name)
        };
        b = add_group(b, c, &p)?;
    }
    Ok(b)
}

/// Encode a captured tree (rooted at `/`) as HDF5 file bytes.
pub fn encode(root: &H5Group) -> Result<Vec<u8>> {
    let b = add_group(hdf5_writer::Hdf5Builder::new(), root, "")?;
    let plan = b.into_plan()?;
    Ok(plan.encode(hdf5_writer::WriteOptions::default())?)
}

/// Write a captured tree as an HDF5 file.
pub fn write_file(path: &std::path::Path, root: &H5Group) -> Result<()> {
    let bytes = encode(root)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, bytes).with_context(|| format!("write {}", path.display()))
}

/// Open an HDF5 file read-only (memory-mapped by the reader).
pub fn open(path: &std::path::Path) -> Result<hdf5_reader::Hdf5File> {
    if !path.exists() {
        return Err(crate::error::SonataError::new(
            crate::error::ErrorKind::NotFound,
            "HDF5 file not found",
        )
        .with_path(path)
        .into_anyhow());
    }
    hdf5_reader::Hdf5File::open(path).map_err(|e| {
        crate::error::SonataError::new(crate::error::ErrorKind::Hdf5, format!("open: {e}"))
            .with_path(path)
            .into_anyhow()
    })
}

// ------------------------------------------------------------------ compare

/// Field-by-field differences between two captured trees (empty: equal).
/// Empty groups are not compared (HDF5 writers cannot create a group that
/// holds nothing); a scalar variable-length string attribute compares equal
/// to a one-element vector of the same value.
pub fn diff_groups(a: &H5Group, b: &H5Group, path: &str, out: &mut Vec<String>) {
    let attrs = |g: &H5Group| -> Vec<H5Attr> { g.attrs.clone() };
    diff_attrs(&attrs(a), &attrs(b), path, out);
    for da in &a.datasets {
        let p = format!("{path}/{}", da.name);
        match b.dataset(&da.name) {
            None => out.push(format!("{p}: dataset missing")),
            Some(db) => {
                if !same_dtype(&da.dtype, &db.dtype) {
                    out.push(format!(
                        "{p}: dtype {} != {}",
                        da.dtype.short(),
                        db.dtype.short()
                    ));
                }
                if da.shape != db.shape {
                    out.push(format!("{p}: shape {:?} != {:?}", da.shape, db.shape));
                }
                if da.values != db.values {
                    out.push(format!("{p}: values differ"));
                }
                diff_attrs(&da.attrs, &db.attrs, &p, out);
            }
        }
    }
    for db in &b.datasets {
        if a.dataset(&db.name).is_none() {
            out.push(format!("{path}/{}: extra dataset", db.name));
        }
    }
    for ga in &a.groups {
        let p = format!("{path}/{}", ga.name);
        match b.group(&ga.name) {
            None if ga.value_count() == 0 && ga.attrs.is_empty() => {}
            None => out.push(format!("{p}: group missing")),
            Some(gb) => diff_groups(ga, gb, &p, out),
        }
    }
    for gb in &b.groups {
        if a.group(&gb.name).is_none() && (gb.value_count() > 0 || !gb.attrs.is_empty()) {
            out.push(format!("{path}/{}: extra group", gb.name));
        }
    }
}

fn same_dtype(a: &Dtype, b: &Dtype) -> bool {
    match (a, b) {
        // Character set and padding are encodings of the same characters.
        (
            Dtype::Str {
                vlen: v1, size: s1, ..
            },
            Dtype::Str {
                vlen: v2, size: s2, ..
            },
        ) => v1 == v2 && (*v1 || s1 == s2),
        _ => a == b,
    }
}

fn diff_attrs(a: &[H5Attr], b: &[H5Attr], path: &str, out: &mut Vec<String>) {
    for x in a {
        match b.iter().find(|y| y.name == x.name) {
            None => out.push(format!("{path}@{}: attribute missing", x.name)),
            Some(y) => {
                if !same_dtype(&x.dtype, &y.dtype) {
                    out.push(format!(
                        "{path}@{}: dtype {} != {}",
                        x.name,
                        x.dtype.short(),
                        y.dtype.short()
                    ));
                }
                let scalar_vs_one = (x.shape.is_empty() && y.shape == [1])
                    || (y.shape.is_empty() && x.shape == [1]);
                if x.shape != y.shape && !(scalar_vs_one && x.dtype.is_string()) {
                    out.push(format!(
                        "{path}@{}: shape {:?} != {:?}",
                        x.name, x.shape, y.shape
                    ));
                }
                if x.values != y.values {
                    out.push(format!("{path}@{}: values differ", x.name));
                }
            }
        }
    }
    for y in b {
        if !a.iter().any(|x| x.name == y.name) {
            out.push(format!("{path}@{}: extra attribute", y.name));
        }
    }
}
