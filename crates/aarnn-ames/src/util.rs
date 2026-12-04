// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Shared helpers: deterministic seed derivation, Gaussian samples,
//! canonical content hashing, atomic file writes and cancellation.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::{AmesError, Result};

/// SplitMix64 finaliser. Used to derive independent, order-free seeds from
/// (run seed, tag) pairs so results never depend on thread scheduling.
pub fn mix(seed: u64, tag: u64) -> u64 {
    let mut z = seed ^ tag.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Hash a string tag to a u64 (FNV-1a) for use with [`mix`].
pub fn tag(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Standard normal sample (Box-Muller) from a seeded generator.
pub fn normal(rng: &mut fastrand::Rng) -> f64 {
    let u1 = rng.f64().max(1e-300);
    let u2 = rng.f64();
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

/// Truncated normal: N(0, sigma) clipped to +-limit.
pub fn truncated_normal(rng: &mut fastrand::Rng, sigma: f64, limit: f64) -> f64 {
    (normal(rng) * sigma).clamp(-limit, limit)
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            // Integers verbatim; floats at 12 significant digits so a value
            // that went through a JSON file (serde_json's default float
            // parser may differ by one ulp) hashes identically.
            if n.is_f64() {
                let x = n.as_f64().unwrap_or(0.0);
                if x == x.trunc() && x.abs() < 1e15 {
                    out.push_str(&format!("{}", x as i64));
                } else {
                    out.push_str(&format!("{x:.11e}"));
                }
            } else {
                out.push_str(&n.to_string());
            }
        }
        Value::String(s) => out.push_str(&Value::String(s.clone()).to_string()),
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(x, out);
            }
            out.push(']');
        }
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                write_canonical(&m[*k], out);
            }
            out.push('}');
        }
    }
}

/// Canonical JSON (sorted keys, no whitespace) independent of serde_json's
/// map ordering feature. Non-finite floats serialise as `null` (serde_json).
pub fn canonical_json<T: Serialize>(value: &T) -> Result<String> {
    let v = serde_json::to_value(value).map_err(|e| AmesError::json("canonical form", e))?;
    let mut s = String::new();
    write_canonical(&v, &mut s);
    Ok(s)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Content hash of any serialisable value (SHA-256 of its canonical JSON).
pub fn content_hash<T: Serialize>(value: &T) -> Result<String> {
    Ok(sha256_hex(canonical_json(value)?.as_bytes()))
}

/// Write a file atomically: temporary sibling, fsync, rename. A crash leaves
/// either the old or the new file, never a torn one.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| AmesError::io(dir, e))?;
    let name = path
        .file_name()
        .ok_or_else(|| AmesError::invalid(format!("not a file path: {}", path.display())))?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        name.to_string_lossy(),
        std::process::id()
    ));
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| AmesError::io(&tmp, e))?;
        f.write_all(bytes).map_err(|e| AmesError::io(&tmp, e))?;
        f.sync_all().map_err(|e| AmesError::io(&tmp, e))?;
    }
    std::fs::rename(&tmp, path).map_err(|e| AmesError::io(path, e))?;
    Ok(())
}

/// Serialise to pretty JSON and write atomically.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|e| AmesError::json(path.display().to_string(), e))?;
    atomic_write(path, &bytes)
}

const EXACT_PREFIX: &str = "f64:";

fn encode_floats(v: Value) -> Value {
    match v {
        Value::Number(n) if n.is_f64() => Value::String(format!(
            "{EXACT_PREFIX}{:016x}",
            n.as_f64().unwrap_or(0.0).to_bits()
        )),
        Value::Array(a) => Value::Array(a.into_iter().map(encode_floats).collect()),
        Value::Object(m) => {
            Value::Object(m.into_iter().map(|(k, x)| (k, encode_floats(x))).collect())
        }
        other => other,
    }
}

fn decode_floats(v: Value) -> Value {
    match v {
        Value::String(s) if s.len() == EXACT_PREFIX.len() + 16 && s.starts_with(EXACT_PREFIX) => {
            match u64::from_str_radix(&s[EXACT_PREFIX.len()..], 16)
                .ok()
                .and_then(|b| serde_json::Number::from_f64(f64::from_bits(b)))
            {
                Some(n) => Value::Number(n),
                None => Value::String(s),
            }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(decode_floats).collect()),
        Value::Object(m) => {
            Value::Object(m.into_iter().map(|(k, x)| (k, decode_floats(x))).collect())
        }
        other => other,
    }
}

/// Write JSON whose floats survive a read bit-for-bit (each float stored
/// as its IEEE-754 bit pattern). Used for resumable checkpoints, where a
/// one-ulp change would make a resumed search diverge.
pub fn write_json_exact<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let v =
        serde_json::to_value(value).map_err(|e| AmesError::json(path.display().to_string(), e))?;
    write_json(path, &encode_floats(v))
}

pub fn read_json_exact<T: serde::de::DeserializeOwned>(path: &Path, max_bytes: u64) -> Result<T> {
    let v: Value = read_json(path, max_bytes)?;
    serde_json::from_value(decode_floats(v))
        .map_err(|e| AmesError::json(path.display().to_string(), e))
}

/// Read and parse a JSON file with a size bound (bad input never exhausts
/// memory).
pub fn read_json<T: serde::de::DeserializeOwned>(path: &Path, max_bytes: u64) -> Result<T> {
    let meta = std::fs::metadata(path).map_err(|e| AmesError::io(path, e))?;
    if meta.len() > max_bytes {
        return Err(AmesError::Limit(format!(
            "{} is {} bytes; the limit is {max_bytes}",
            path.display(),
            meta.len()
        )));
    }
    let raw = std::fs::read(path).map_err(|e| AmesError::io(path, e))?;
    serde_json::from_slice(&raw).map_err(|e| AmesError::json(path.display().to_string(), e))
}

/// Cooperative cancellation. Long jobs poll it between evaluations and stop
/// at the next checkpoint boundary.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// The flag, for registration with signal handlers.
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

/// Finite-or-default helper for metrics computed from user data.
pub fn finite_or(x: f64, default: f64) -> f64 {
    if x.is_finite() { x } else { default }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_keys() {
        let a = serde_json::json!({"b": 1, "a": {"d": 2, "c": [1, 2]}});
        assert_eq!(
            canonical_json(&a).unwrap(),
            r#"{"a":{"c":[1,2],"d":2},"b":1}"#
        );
    }

    #[test]
    fn canonical_floats_survive_a_file_round_trip() {
        let v = serde_json::json!({"x": 0.1 + 0.2, "y": 1.0e-7 / 3.0, "z": 2.0});
        let s = serde_json::to_string(&v).unwrap();
        let back: Value = serde_json::from_str(&s).unwrap();
        assert_eq!(canonical_json(&v).unwrap(), canonical_json(&back).unwrap());
        assert!(canonical_json(&v).unwrap().contains("\"z\":2"));
    }

    #[test]
    fn exact_json_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("e.json");
        let xs: Vec<f64> = (1..200)
            .map(|i| (i as f64).sqrt() / 7.0 + 1e-17 * i as f64)
            .collect();
        write_json_exact(&p, &xs).unwrap();
        let back: Vec<f64> = read_json_exact(&p, 1 << 20).unwrap();
        assert_eq!(xs, back);
    }

    #[test]
    fn mix_is_deterministic_and_spreads() {
        assert_eq!(mix(1, 2), mix(1, 2));
        assert_ne!(mix(1, 2), mix(1, 3));
        assert_ne!(mix(1, 2), mix(2, 2));
    }

    #[test]
    fn atomic_write_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x.json");
        write_json(&p, &serde_json::json!({"k": 1})).unwrap();
        let v: Value = read_json(&p, 1024).unwrap();
        assert_eq!(v["k"], 1);
        assert!(read_json::<Value>(&p, 2).is_err());
    }
}
