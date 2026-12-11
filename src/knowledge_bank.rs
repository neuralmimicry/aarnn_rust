// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Expert banks: many knowledge regions served by one process (Evelyn's
//! Qwen4 stage Q4-4).
//!
//! A mixture-of-experts layer has many feed-forward blocks. Qwen4-35B-A3B has
//! 256 routed experts and one shared expert in each layer. Every block is an
//! ordinary knowledge region ([`FfnRegion`]): its own gate and up neuron
//! populations, active dendrites and synapses, run with AARNN's neuron
//! kernels and membrane noise. A bank holds the regions of one or more
//! layers, keyed by block (`"0:17"` is layer 0's expert 17, `"0:shared"` its
//! shared expert), and evaluates the blocks a request names on one input.
//!
//! The router stays with the caller. Evelyn chooses the experts for each
//! token, asks the bank for exactly those blocks and weights their outputs,
//! so only the populations selected for a token are driven.
//!
//! Regions evaluated together get independent noise streams (salted by
//! their key). The hidden channels of all the regions in a request are
//! pooled and split into shards, so a request for nine small experts keeps
//! every core busy. Regions are read from disk on first use and kept in
//! memory, up to an optional byte budget beyond which the least recently
//! used are dropped and re-read when next needed.
//!
//! # Wire protocol
//!
//! Little-endian, repeated per request on one connection:
//! - request: `u32` [`BANK_REQUEST_MAGIC`], `u32 count`, then `count` keys
//!   (`u32` byte length, UTF-8 bytes), then `u32 n` and `n` f32 input values;
//! - response: `u32 status` ([`STATUS_OK`] = 0), `u32 count`, then per key
//!   `u32 m` and `m` f32 output values, in the order of the request.
//!
//! On a non-zero status the response has no outputs and the server closes
//! the connection.

use crate::knowledge_region::FfnRegion;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// First word of every bank request: `AKB1` in little-endian byte order.
pub const BANK_REQUEST_MAGIC: u32 = u32::from_le_bytes(*b"AKB1");
/// The request ran; outputs follow.
pub const STATUS_OK: u32 = 0;
/// The request was malformed or its input width is wrong.
pub const STATUS_BAD_REQUEST: u32 = 1;
/// A region failed to run.
pub const STATUS_RUN_FAILED: u32 = 2;
/// A key names no region of the bank.
pub const STATUS_UNKNOWN_REGION: u32 = 3;

/// Most regions one request may name.
pub const MAX_KEYS: usize = 4096;
/// Longest key, in bytes.
pub const MAX_KEY_BYTES: usize = 256;
/// Widest input or output vector.
pub const MAX_WIDTH: usize = 1 << 22;

/// `bank.json`: the regions of a bank and the shared input/output width.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BankManifest {
    /// Always 1.
    pub schema_version: u32,
    pub name: String,
    /// Input width of every region.
    pub inputs: usize,
    /// Output width of every region.
    pub outputs: usize,
    /// Region key to its `mesh.json`, relative to the manifest's directory
    /// unless absolute.
    pub regions: BTreeMap<String, PathBuf>,
}

/// One bank request: the regions to run and their common input.
#[derive(Clone, Debug, PartialEq)]
pub struct BankRequest {
    pub keys: Vec<String>,
    pub x: Vec<f32>,
}

fn invalid(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_f32s(r: &mut impl Read, n: usize) -> io::Result<Vec<f32>> {
    let mut bytes = vec![0u8; n * 4];
    r.read_exact(&mut bytes)?;
    Ok(bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect())
}

fn write_f32s(w: &mut impl Write, values: &[f32]) -> io::Result<()> {
    let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    w.write_all(&bytes)
}

fn width(n: usize) -> io::Result<u32> {
    if n > MAX_WIDTH {
        return Err(invalid(format!("width {n} exceeds {MAX_WIDTH}")));
    }
    Ok(n as u32)
}

/// Read one request. `Ok(None)` means the peer closed the connection
/// cleanly before a new request; a malformed request is an
/// [`io::ErrorKind::InvalidData`] error.
pub fn read_request(r: &mut impl Read) -> io::Result<Option<BankRequest>> {
    let magic = match read_u32(r) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    };
    if magic != BANK_REQUEST_MAGIC {
        return Err(invalid(format!(
            "not a bank request (first word {magic:#x})"
        )));
    }
    let count = read_u32(r)? as usize;
    if count == 0 || count > MAX_KEYS {
        return Err(invalid(format!("{count} regions requested (1-{MAX_KEYS})")));
    }
    let mut keys = Vec::with_capacity(count);
    for _ in 0..count {
        let len = read_u32(r)? as usize;
        if len == 0 || len > MAX_KEY_BYTES {
            return Err(invalid(format!("key of {len} bytes (1-{MAX_KEY_BYTES})")));
        }
        let mut b = vec![0u8; len];
        r.read_exact(&mut b)?;
        keys.push(String::from_utf8(b).map_err(|_| invalid("key is not UTF-8"))?);
    }
    let n = read_u32(r)? as usize;
    if n == 0 || n > MAX_WIDTH {
        return Err(invalid(format!("input width {n} (1-{MAX_WIDTH})")));
    }
    let x = read_f32s(r, n)?;
    if x.iter().any(|v| !v.is_finite()) {
        return Err(invalid("non-finite input value"));
    }
    Ok(Some(BankRequest { keys, x }))
}

/// Write one request (see the module's wire protocol).
pub fn write_request<K: AsRef<str>>(w: &mut impl Write, keys: &[K], x: &[f32]) -> io::Result<()> {
    if keys.is_empty() || keys.len() > MAX_KEYS {
        return Err(invalid(format!("{} keys (1-{MAX_KEYS})", keys.len())));
    }
    let mut head = Vec::with_capacity(8 + keys.len() * 12);
    head.extend_from_slice(&BANK_REQUEST_MAGIC.to_le_bytes());
    head.extend_from_slice(&(keys.len() as u32).to_le_bytes());
    for k in keys {
        let k = k.as_ref().as_bytes();
        if k.is_empty() || k.len() > MAX_KEY_BYTES {
            return Err(invalid(format!("key of {} bytes", k.len())));
        }
        head.extend_from_slice(&(k.len() as u32).to_le_bytes());
        head.extend_from_slice(k);
    }
    head.extend_from_slice(&width(x.len())?.to_le_bytes());
    w.write_all(&head)?;
    write_f32s(w, x)
}

/// Write one response. Outputs are sent only with [`STATUS_OK`].
pub fn write_response(w: &mut impl Write, status: u32, outputs: &[Vec<f32>]) -> io::Result<()> {
    w.write_all(&status.to_le_bytes())?;
    if status != STATUS_OK {
        return w.write_all(&0u32.to_le_bytes());
    }
    w.write_all(&(outputs.len() as u32).to_le_bytes())?;
    for y in outputs {
        w.write_all(&width(y.len())?.to_le_bytes())?;
        write_f32s(w, y)?;
    }
    Ok(())
}

/// Read one response: the outputs, or an error naming a non-zero status.
pub fn read_response(r: &mut impl Read) -> io::Result<Vec<Vec<f32>>> {
    let status = read_u32(r)?;
    let count = read_u32(r)? as usize;
    if status != STATUS_OK {
        return Err(io::Error::other(format!("bank returned status {status}")));
    }
    if count > MAX_KEYS {
        return Err(invalid(format!("{count} outputs")));
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let m = read_u32(r)? as usize;
        if m > MAX_WIDTH {
            return Err(invalid(format!("output width {m}")));
        }
        out.push(read_f32s(r, m)?);
    }
    Ok(out)
}

/// Noise salt of the region stored under `key`: a 64-bit FNV-1a hash of the
/// key, mixed by SplitMix64, never zero.
pub fn key_salt(key: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let mut z = h.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (z ^ (z >> 31)).max(1)
}

/// Statistics of one bank request.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct BankStats {
    /// Regions evaluated.
    pub regions: usize,
    /// AARNN neurons simulated.
    pub neurons: u64,
    /// Total neuron-steps simulated (compute cost).
    pub neuron_steps: u64,
    pub shards: usize,
    /// Regions read from disk for this request.
    pub loads: u64,
}

struct Cached {
    region: Arc<FfnRegion>,
    bytes: u64,
    used: u64,
}

#[derive(Default)]
struct Cache {
    regions: HashMap<String, Cached>,
    bytes: u64,
    clock: u64,
    loads: u64,
}

/// A bank of knowledge regions keyed by block (see the module docs).
pub struct RegionBank {
    manifest: BankManifest,
    paths: BTreeMap<String, PathBuf>,
    budget: Option<u64>,
    cache: Mutex<Cache>,
}

impl RegionBank {
    /// Read `bank.json` and check that every region's mesh file exists.
    /// Regions are loaded on first use; `budget` caps the bytes of synapse
    /// weights kept in memory (`None`: keep every region once loaded).
    pub fn open(manifest_path: &Path, budget: Option<u64>) -> io::Result<Self> {
        let text = std::fs::read_to_string(manifest_path)?;
        let manifest: BankManifest =
            serde_json::from_str(&text).map_err(|e| invalid(e.to_string()))?;
        if manifest.schema_version != 1 {
            return Err(invalid(format!(
                "bank schema_version {} (expected 1)",
                manifest.schema_version
            )));
        }
        if manifest.inputs == 0
            || manifest.outputs == 0
            || manifest.inputs > MAX_WIDTH
            || manifest.outputs > MAX_WIDTH
        {
            return Err(invalid("bank widths must be between 1 and MAX_WIDTH"));
        }
        if manifest.regions.is_empty() {
            return Err(invalid("bank has no regions"));
        }
        let base = manifest_path.parent().unwrap_or(Path::new("."));
        let mut paths = BTreeMap::new();
        for (key, file) in &manifest.regions {
            if key.is_empty() || key.len() > MAX_KEY_BYTES {
                return Err(invalid(format!("bad region key {key:?}")));
            }
            let path = if file.is_absolute() {
                file.clone()
            } else {
                base.join(file)
            };
            if !path.is_file() {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("region {key}: {} not found", path.display()),
                ));
            }
            paths.insert(key.clone(), path);
        }
        Ok(Self {
            manifest,
            paths,
            budget,
            cache: Mutex::new(Cache::default()),
        })
    }

    pub fn name(&self) -> &str {
        &self.manifest.name
    }

    pub fn inputs(&self) -> usize {
        self.manifest.inputs
    }

    pub fn outputs(&self) -> usize {
        self.manifest.outputs
    }

    /// Region keys, in order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.paths.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }

    /// Regions read from disk so far (first loads and reloads after
    /// eviction).
    pub fn loads(&self) -> u64 {
        self.cache.lock().map_or(0, |c| c.loads)
    }

    /// Synapse bytes currently held in memory.
    pub fn resident_bytes(&self) -> u64 {
        self.cache.lock().map_or(0, |c| c.bytes)
    }

    /// The region stored under `key`, loading it if needed. The second value
    /// is true when it was read from disk by this call.
    pub fn region(&self, key: &str) -> io::Result<(Arc<FfnRegion>, bool)> {
        let path = self
            .paths
            .get(key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no region {key:?}")))?;
        {
            let mut c = self
                .cache
                .lock()
                .map_err(|_| io::Error::other("bank cache lock poisoned"))?;
            c.clock += 1;
            let now = c.clock;
            if let Some(hit) = c.regions.get_mut(key) {
                hit.used = now;
                return Ok((Arc::clone(&hit.region), false));
            }
        }
        // Read outside the lock so other connections keep running.
        let region = FfnRegion::load(path)?;
        if region.inputs() != self.manifest.inputs || region.outputs() != self.manifest.outputs {
            return Err(invalid(format!(
                "region {key}: {} -> {}, bank is {} -> {}",
                region.inputs(),
                region.outputs(),
                self.manifest.inputs,
                self.manifest.outputs
            )));
        }
        let h = region.hidden() as u64;
        let bytes = 4 * (2 * h * region.inputs() as u64 + h * region.outputs() as u64 + h);
        let region = Arc::new(region);
        let mut c = self
            .cache
            .lock()
            .map_err(|_| io::Error::other("bank cache lock poisoned"))?;
        c.clock += 1;
        let now = c.clock;
        if let Some(hit) = c.regions.get_mut(key) {
            // Another connection loaded it meanwhile.
            hit.used = now;
            return Ok((Arc::clone(&hit.region), false));
        }
        c.loads += 1;
        if let Some(budget) = self.budget {
            while c.bytes + bytes > budget && !c.regions.is_empty() {
                let oldest = c
                    .regions
                    .iter()
                    .min_by_key(|(_, v)| v.used)
                    .map(|(k, _)| k.clone())
                    .expect("non-empty cache");
                if let Some(gone) = c.regions.remove(&oldest) {
                    c.bytes -= gone.bytes;
                }
            }
        }
        c.bytes += bytes;
        c.regions.insert(
            key.to_string(),
            Cached {
                region: Arc::clone(&region),
                bytes,
                used: now,
            },
        );
        Ok((region, true))
    }

    /// Load every region now (subject to the budget), so the first requests
    /// do not wait for disk. Returns the number loaded.
    pub fn preload(&self) -> io::Result<usize> {
        let mut n = 0;
        for key in self.paths.keys() {
            if self.region(key)?.1 {
                n += 1;
            }
        }
        Ok(n)
    }

    /// Evaluate the regions named by `keys` on the common input `x`, with
    /// their hidden channels pooled into `shards` parallel shards (0 = one
    /// per available core). Outputs are in the order of `keys`. Each region
    /// is simulated exactly as [`FfnRegion::run_salted`] with its key's salt
    /// ([`key_salt`]) would simulate it alone.
    pub fn run<K: AsRef<str>>(
        &self,
        keys: &[K],
        x: &[f32],
        shards: usize,
    ) -> io::Result<(Vec<Vec<f32>>, BankStats)> {
        if x.len() != self.inputs() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("input width {} (bank takes {})", x.len(), self.inputs()),
            ));
        }
        let mut regions = Vec::with_capacity(keys.len());
        let mut loads = 0u64;
        for k in keys {
            let (region, loaded) = self.region(k.as_ref())?;
            loads += u64::from(loaded);
            regions.push((region, key_salt(k.as_ref())));
        }
        // Dendritic summation for every region, in parallel.
        let currents: Vec<(Vec<f32>, Vec<f32>)> = std::thread::scope(|s| {
            let handles: Vec<_> = regions
                .iter()
                .map(|(r, _)| s.spawn(move || r.currents(x)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("bank currents panicked"))
                .collect::<io::Result<Vec<_>>>()
        })?;
        // Pool the hidden channels of every region and split them evenly.
        let offsets: Vec<usize> = regions
            .iter()
            .scan(0usize, |acc, (r, _)| {
                let o = *acc;
                *acc += r.hidden();
                Some(o)
            })
            .collect();
        let total: usize = regions.iter().map(|(r, _)| r.hidden()).sum();
        if total == 0 {
            return Err(invalid("requested regions have no hidden channels"));
        }
        let shards = if shards == 0 {
            crate::affinity::process_parallelism()
        } else {
            shards
        }
        .clamp(1, total);
        let chunk = total.div_ceil(shards);
        // Per shard: (region index, first channel, h values, neurons).
        type Piece = (usize, usize, Vec<f32>, u64);
        let pieces: Vec<Vec<Piece>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..shards)
                .map(|sh| {
                    let (regions, currents, offsets) = (&regions, &currents, &offsets);
                    s.spawn(move || {
                        let (lo, hi) = ((sh * chunk).min(total), ((sh + 1) * chunk).min(total));
                        let mut out = Vec::new();
                        for (ri, ((region, salt), (z, u))) in
                            regions.iter().zip(currents).enumerate()
                        {
                            let (start, end) = (offsets[ri], offsets[ri] + region.hidden());
                            let (a, b) = (lo.max(start), hi.min(end));
                            if a < b {
                                let (h, n) = region.channels(z, u, a - start..b - start, *salt);
                                out.push((ri, a - start, h, n));
                            }
                        }
                        out
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().expect("bank shard panicked"))
                .collect()
        });
        let mut hidden: Vec<Vec<f32>> =
            regions.iter().map(|(r, _)| vec![0.0; r.hidden()]).collect();
        let mut neurons = vec![0u64; regions.len()];
        for (ri, start, h, n) in pieces.into_iter().flatten() {
            hidden[ri][start..start + h.len()].copy_from_slice(&h);
            neurons[ri] += n;
        }
        let outputs: Vec<Vec<f32>> = regions
            .iter()
            .zip(&hidden)
            .map(|((r, _), h)| r.readout(h))
            .collect();
        let stats = BankStats {
            regions: regions.len(),
            neurons: neurons.iter().sum(),
            neuron_steps: regions
                .iter()
                .zip(&neurons)
                .map(|((r, _), n)| n * r.steps_per_neuron())
                .sum(),
            shards,
            loads,
        };
        Ok((outputs, stats))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LIFParams;
    use crate::knowledge::KnowledgeNeuron;
    use crate::knowledge_region::{DenseIr, FfnMesh, PopulationIr, UnitIr};
    use crate::morphology_contract::knowledge_import::KnowledgeInputPlacementPolicy;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "aarnn-knowledge-bank-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn code(rheobase: f64) -> PopulationIr {
        PopulationIr {
            tonic: 0.05,
            units: (0..6)
                .map(|k| UnitIr {
                    knot: -1.0 + 0.4 * k as f32,
                    direction: if k % 2 == 0 { 1.0 } else { -1.0 },
                    gain: 0.05 + 0.01 * k as f64,
                    weight: 0.3 - 0.1 * k as f32,
                })
                .collect(),
            rheobase,
            max_rate: 0.2,
        }
    }

    fn write(dir: &Path, name: &str, values: &[f32]) {
        std::fs::write(
            dir.join(name),
            values
                .iter()
                .flat_map(|v| v.to_le_bytes())
                .collect::<Vec<_>>(),
        )
        .unwrap();
    }

    /// A region 3 -> `hidden` -> 2 whose weights depend on `seed`.
    fn region(dir: &Path, name: &str, hidden: usize, seed: f32) -> PathBuf {
        let sub = dir.join(name);
        std::fs::create_dir_all(&sub).unwrap();
        let w = |n: usize, k: f32| -> Vec<f32> {
            (0..n)
                .map(|i| ((i as f32 + 1.0) * (seed + k)).sin() * 0.8)
                .collect()
        };
        write(&sub, "gate.f32", &w(3 * hidden, 0.37));
        write(&sub, "up.f32", &w(3 * hidden, 1.91));
        write(&sub, "down.f32", &w(hidden * 2, 2.53));
        write(
            &sub,
            "up_scale.f32",
            &(0..hidden)
                .map(|i| 1.0 + 0.5 * i as f32)
                .collect::<Vec<_>>(),
        );
        let mesh = FfnMesh {
            name: name.into(),
            neuron: KnowledgeNeuron::Lif(LIFParams::default()),
            noise_std: 0.02,
            steps: 120,
            warmup: 12,
            gate: DenseIr {
                inputs: 3,
                outputs: hidden,
                weights_file: "gate.f32".into(),
            },
            up: DenseIr {
                inputs: 3,
                outputs: hidden,
                weights_file: "up.f32".into(),
            },
            down: DenseIr {
                inputs: hidden,
                outputs: 2,
                weights_file: "down.f32".into(),
            },
            gate_code: code(0.05),
            up_code: code(0.06),
            up_scale_file: Some("up_scale.f32".into()),
            input_placement_policy: KnowledgeInputPlacementPolicy::default(),
        };
        let path = sub.join("mesh.json");
        std::fs::write(&path, serde_json::to_vec(&mesh).unwrap()).unwrap();
        path
    }

    fn bank(dir: &Path, regions: &[(&str, usize, f32)]) -> PathBuf {
        let mut map = BTreeMap::new();
        for (key, hidden, seed) in regions {
            let name = key.replace(':', "-");
            region(dir, &name, *hidden, *seed);
            map.insert(key.to_string(), PathBuf::from(format!("{name}/mesh.json")));
        }
        let manifest = BankManifest {
            schema_version: 1,
            name: "fixture".into(),
            inputs: 3,
            outputs: 2,
            regions: map,
        };
        let path = dir.join("bank.json");
        std::fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        path
    }

    const X: [f32; 3] = [0.7, -0.4, 1.1];

    #[test]
    fn a_bank_runs_each_region_as_it_runs_alone_with_its_salt() {
        let dir = TempDir::new("alone");
        let path = bank(
            &dir.0,
            &[("0:1", 5, 0.3), ("0:2", 7, 1.7), ("0:shared", 4, 2.9)],
        );
        let b = RegionBank::open(&path, None).unwrap();
        let keys = ["0:2", "0:shared", "0:1"];
        for shards in [1, 3, 16] {
            let (ys, stats) = b.run(&keys, &X, shards).unwrap();
            assert_eq!(ys.len(), 3);
            let mut neurons = 0;
            for (k, y) in keys.iter().zip(&ys) {
                let (alone, s) = b
                    .region(k)
                    .unwrap()
                    .0
                    .run_salted(&X, 2, key_salt(k))
                    .unwrap();
                assert_eq!(y, &alone, "region {k} with {shards} shards");
                neurons += s.neurons;
            }
            assert_eq!(stats.neurons, neurons);
            assert!(stats.neurons > 0, "the fixture must drive some neurons");
            assert_eq!(stats.neuron_steps, neurons * 132);
            assert_eq!(stats.regions, 3);
        }
        assert_eq!(b.loads(), 3);
    }

    #[test]
    fn regions_in_one_bank_get_independent_noise() {
        let dir = TempDir::new("noise");
        // Two keys for the same weights: only the noise salt differs.
        let path = bank(&dir.0, &[("0:1", 6, 0.3), ("1:1", 6, 0.3)]);
        let b = RegionBank::open(&path, None).unwrap();
        let (ys, _) = b.run(&["0:1", "1:1"], &X, 2).unwrap();
        assert_ne!(ys[0], ys[1]);
        let (again, _) = b.run(&["1:1", "0:1"], &X, 5).unwrap();
        assert_eq!(again[0], ys[1]);
        assert_eq!(again[1], ys[0]);
    }

    #[test]
    fn unknown_keys_and_wrong_widths_are_errors() {
        let dir = TempDir::new("errors");
        let path = bank(&dir.0, &[("0:1", 3, 0.3)]);
        let b = RegionBank::open(&path, None).unwrap();
        let e = b.run(&["0:9"], &X, 1).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        let e = b.run(&["0:1"], &X[..2], 1).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        // A manifest naming a missing mesh is refused when opened.
        let mut m: BankManifest =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        m.regions.insert("0:2".into(), "missing/mesh.json".into());
        std::fs::write(&path, serde_json::to_vec(&m).unwrap()).unwrap();
        assert!(RegionBank::open(&path, None).is_err());
    }

    #[test]
    fn a_budget_keeps_the_most_recently_used_regions() {
        let dir = TempDir::new("budget");
        let path = bank(&dir.0, &[("0:1", 4, 0.3), ("0:2", 4, 0.9), ("0:3", 4, 1.4)]);
        // Each region holds 4 * (2*4*3 + 4*2 + 4) = 144 bytes; keep two.
        let b = RegionBank::open(&path, Some(300)).unwrap();
        let (first, _) = b.run(&["0:1"], &X, 1).unwrap();
        b.run(&["0:2"], &X, 1).unwrap();
        b.run(&["0:3"], &X, 1).unwrap(); // evicts 0:1
        assert_eq!(b.loads(), 3);
        assert_eq!(b.resident_bytes(), 288);
        b.run(&["0:3", "0:2"], &X, 1).unwrap();
        assert_eq!(b.loads(), 3);
        let (again, stats) = b.run(&["0:1"], &X, 1).unwrap();
        assert_eq!(stats.loads, 1);
        assert_eq!(b.loads(), 4);
        assert_eq!(again, first, "a reloaded region gives the same output");
    }

    #[test]
    fn requests_and_responses_round_trip() {
        let mut buf = Vec::new();
        write_request(&mut buf, &["0:17", "0:shared"], &[1.0, -2.5, 3.25]).unwrap();
        write_request(&mut buf, &["1:3"], &[0.5]).unwrap();
        let mut r = buf.as_slice();
        assert_eq!(
            read_request(&mut r).unwrap().unwrap(),
            BankRequest {
                keys: vec!["0:17".into(), "0:shared".into()],
                x: vec![1.0, -2.5, 3.25],
            }
        );
        assert_eq!(read_request(&mut r).unwrap().unwrap().keys, vec!["1:3"]);
        assert!(read_request(&mut r).unwrap().is_none());

        let mut buf = Vec::new();
        let ys = vec![vec![1.5, 2.5], vec![-0.25, 0.0]];
        write_response(&mut buf, STATUS_OK, &ys).unwrap();
        write_response(&mut buf, STATUS_UNKNOWN_REGION, &ys).unwrap();
        let mut r = buf.as_slice();
        assert_eq!(read_response(&mut r).unwrap(), ys);
        let e = read_response(&mut r).unwrap_err();
        assert!(e.to_string().contains("status 3"), "{e}");
    }

    #[test]
    fn malformed_requests_are_invalid_data() {
        // The single-region protocol starts with the input width.
        let mut single = Vec::new();
        single.extend_from_slice(&3u32.to_le_bytes());
        single.extend_from_slice(&[0u8; 12]);
        let e = read_request(&mut single.as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);

        let mut too_many = Vec::new();
        too_many.extend_from_slice(&BANK_REQUEST_MAGIC.to_le_bytes());
        too_many.extend_from_slice(&(MAX_KEYS as u32 + 1).to_le_bytes());
        let e = read_request(&mut too_many.as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);

        let mut nan = Vec::new();
        write_request(&mut nan, &["0:1"], &[f32::NAN]).unwrap();
        let e = read_request(&mut nan.as_slice()).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn salts_differ_between_keys_and_are_never_zero() {
        let keys: Vec<String> = (0..2)
            .flat_map(|l| {
                (0..256)
                    .map(move |e| format!("{l}:{e}"))
                    .chain([format!("{l}:shared")])
            })
            .collect();
        let salts: std::collections::HashSet<u64> = keys.iter().map(|k| key_salt(k)).collect();
        assert_eq!(salts.len(), keys.len());
        assert!(!salts.contains(&0));
    }
}
