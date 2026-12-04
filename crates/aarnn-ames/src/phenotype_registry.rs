// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Phenotype registry (AMES module `phenotype-registry`).
//!
//! A versioned, content-addressed store of validated circuit configurations
//! ("phenotypes") with their biological reference, hardware and operating
//! conditions, calibration, resource requirements, measured fidelity (both
//! verdicts) and provenance, for reuse when building larger systems.
//!
//! - Record id = SHA-256 of the record's canonical JSON. Records are
//!   immutable files (`records/<id>.json`, created with `create_new`);
//!   reading verifies the hash.
//! - Versions are per phenotype name and monotonic. Registering content
//!   that is already present (same content key, i.e. the record with
//!   version 0) is idempotent and returns the existing id.
//! - `index.json` is rewritten atomically under a lock file; it can always
//!   be rebuilt from `records/` ([`Registry::rebuild_index`]).
//! - Wall-clock registration time lives in an unhashed envelope so content
//!   hashes stay reproducible.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::circuit_ir::Circuit;
use crate::error::{AmesError, Result};
use crate::fidelity_evaluator::{AcceptanceThresholds, Metrics, Verdict};
use crate::resource_estimator::ResourceEstimate;
use crate::util;

pub const REGISTRY_SCHEMA: u32 = 1;
const MAX_RECORD_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferenceSummary {
    pub id: String,
    pub name: String,
    pub source_kind: String,
    pub file_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HardwareContext {
    pub device: String,
    /// e.g. "AN231E04 resource model from DS21 rev 2.1" or a board serial.
    pub revision: String,
    pub backend: String,
    /// True when every hardware number is SIMULATED.
    pub simulated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OperatingConditions {
    pub time_scale: f64,
    pub clocks_hz: Vec<f64>,
    pub supply_v: f64,
    pub temperature_c: f64,
    pub autonull: bool,
    pub mismatch_seeds: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FidelitySummary {
    pub biological: Verdict,
    pub functional: Verdict,
    pub heldout_metrics: Metrics,
    pub thresholds: AcceptanceThresholds,
    pub train_suite_hash: String,
    pub heldout_suite_hash: String,
    /// Worst-case held-out coincidence across device instances.
    pub robustness_min_coincidence: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Provenance {
    pub ames_version: String,
    pub git_commit: Option<String>,
    pub seed: u64,
    pub command: Vec<String>,
    /// What produced this phenotype (optimiser run, GNAT candidate, ...).
    pub origin: String,
    pub parent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhenotypeRecord {
    pub schema: u32,
    pub name: String,
    pub version: u32,
    pub biological_reference: ReferenceSummary,
    pub circuit: Circuit,
    pub circuit_hash: String,
    pub hardware: HardwareContext,
    pub operating_conditions: OperatingConditions,
    pub calibration: Option<serde_json::Value>,
    pub resources: ResourceEstimate,
    pub fidelity: FidelitySummary,
    pub provenance: Provenance,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub id: String,
    pub content_key: String,
    pub registered_at_unix: u64,
    pub record: PhenotypeRecord,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub id: String,
    pub content_key: String,
    pub name: String,
    pub version: u32,
    pub reference_id: String,
    pub biological_pass: bool,
    pub functional_pass: bool,
    pub chips: u32,
    pub energy_j_per_bio_s: f64,
    pub simulated: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Index {
    pub schema: u32,
    pub entries: Vec<IndexEntry>,
}

pub struct Registry {
    root: PathBuf,
}

struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Registry {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        let rec = root.join("records");
        std::fs::create_dir_all(&rec).map_err(|e| AmesError::io(&rec, e))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn lock(&self) -> Result<Lock> {
        let p = self.root.join("registry.lock");
        for attempt in 0..200 {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
            {
                Ok(_) => return Ok(Lock(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Break a stale lock (> 120 s old; a crashed writer).
                    if let Ok(m) = std::fs::metadata(&p)
                        && let Ok(age) = m.modified().map(|t| t.elapsed().unwrap_or_default())
                        && age.as_secs() > 120
                    {
                        let _ = std::fs::remove_file(&p);
                        continue;
                    }
                    let _ = attempt;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => return Err(AmesError::io(&p, e)),
            }
        }
        Err(AmesError::Registry(format!(
            "could not take {} (another writer?)",
            p.display()
        )))
    }

    pub fn index(&self) -> Result<Index> {
        let p = self.root.join("index.json");
        if !p.exists() {
            return Ok(Index {
                schema: REGISTRY_SCHEMA,
                entries: Vec::new(),
            });
        }
        util::read_json(&p, MAX_RECORD_BYTES)
    }

    fn content_key(record: &PhenotypeRecord) -> Result<String> {
        let mut r = record.clone();
        r.version = 0;
        util::content_hash(&r)
    }

    /// Register a record; assigns the next version of `record.name`.
    pub fn register(&self, mut record: PhenotypeRecord) -> Result<String> {
        if record.schema != REGISTRY_SCHEMA {
            return Err(AmesError::Registry(format!(
                "record schema {} (expected {REGISTRY_SCHEMA})",
                record.schema
            )));
        }
        let circuit_hash = util::content_hash(&record.circuit)?;
        if record.circuit_hash != circuit_hash {
            return Err(AmesError::Registry(
                "circuit_hash does not match the circuit".into(),
            ));
        }
        record.circuit.validate()?;
        let _lock = self.lock()?;
        let mut index = self.index()?;
        let key = Self::content_key(&record)?;
        if let Some(e) = index.entries.iter().find(|e| e.content_key == key) {
            return Ok(e.id.clone());
        }
        record.version = index
            .entries
            .iter()
            .filter(|e| e.name == record.name)
            .map(|e| e.version)
            .max()
            .unwrap_or(0)
            + 1;
        let id = util::content_hash(&record)?;
        let env = Envelope {
            id: id.clone(),
            content_key: key.clone(),
            registered_at_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            record,
        };
        let path = self.root.join("records").join(format!("{id}.json"));
        let bytes = serde_json::to_vec_pretty(&env).map_err(|e| AmesError::json("record", e))?;
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|e| AmesError::io(&path, e))?;
            f.write_all(&bytes).map_err(|e| AmesError::io(&path, e))?;
            f.sync_all().map_err(|e| AmesError::io(&path, e))?;
        }
        let r = &env.record;
        index.schema = REGISTRY_SCHEMA;
        index.entries.push(IndexEntry {
            id: id.clone(),
            content_key: key,
            name: r.name.clone(),
            version: r.version,
            reference_id: r.biological_reference.id.clone(),
            biological_pass: r.fidelity.biological.pass,
            functional_pass: r.fidelity.functional.pass,
            chips: r.resources.chips,
            energy_j_per_bio_s: r.resources.energy_j_per_bio_s,
            simulated: r.hardware.simulated,
        });
        util::write_json(&self.root.join("index.json"), &index)?;
        Ok(id)
    }

    /// Load and verify one record.
    pub fn get(&self, id: &str) -> Result<Envelope> {
        if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(AmesError::invalid(format!("not a phenotype id: {id}")));
        }
        let path = self.root.join("records").join(format!("{id}.json"));
        let env: Envelope = util::read_json(&path, MAX_RECORD_BYTES)?;
        let h = util::content_hash(&env.record)?;
        if h != env.id || h != id {
            return Err(AmesError::Registry(format!(
                "record {id} fails its content hash (recomputed {h})"
            )));
        }
        Ok(env)
    }

    /// Verify every record; returns (id, ok).
    pub fn verify_all(&self) -> Result<Vec<(String, bool)>> {
        let index = self.index()?;
        Ok(index
            .entries
            .iter()
            .map(|e| (e.id.clone(), self.get(&e.id).is_ok()))
            .collect())
    }

    /// Rebuild `index.json` from the immutable records.
    pub fn rebuild_index(&self) -> Result<Index> {
        let _lock = self.lock()?;
        let dir = self.root.join("records");
        let mut entries = Vec::new();
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|e| AmesError::io(&dir, e))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        files.sort();
        for p in files {
            let id = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let env = self.get(&id)?;
            let r = &env.record;
            entries.push(IndexEntry {
                id: env.id.clone(),
                content_key: env.content_key.clone(),
                name: r.name.clone(),
                version: r.version,
                reference_id: r.biological_reference.id.clone(),
                biological_pass: r.fidelity.biological.pass,
                functional_pass: r.fidelity.functional.pass,
                chips: r.resources.chips,
                energy_j_per_bio_s: r.resources.energy_j_per_bio_s,
                simulated: r.hardware.simulated,
            });
        }
        entries.sort_by(|a, b| (&a.name, a.version).cmp(&(&b.name, b.version)));
        let index = Index {
            schema: REGISTRY_SCHEMA,
            entries,
        };
        util::write_json(&self.root.join("index.json"), &index)?;
        Ok(index)
    }
}

/// Short git commit of the working tree, when available (provenance only).
pub fn git_commit() -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--short=12", "HEAD"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::biological_reference::{CanonicalOptions, canonical};
    use crate::circuit_generator::{GeneratorOptions, Genome, generate};
    use crate::fpaa_resource_model::{An231e04, FpaaDevice};
    use crate::resource_estimator::{EnergyModel, estimate};
    use crate::stimulus::Split;

    fn record(name: &str, seed: u64) -> PhenotypeRecord {
        let r = canonical(&CanonicalOptions::default()).unwrap();
        let dev = An231e04::default();
        let c = generate(
            &r,
            &Genome::hybrid(&r.spec),
            &GeneratorOptions::default(),
            Some(dev.model()),
            "t",
        )
        .unwrap();
        let est = estimate(&c, &dev, &EnergyModel::default(), 64);
        let verdict = Verdict {
            pass: false,
            failures: vec!["coincidence at 2.00x tolerance".into()],
            split: Split::HeldOut,
            suite_hash: "h".into(),
        };
        PhenotypeRecord {
            schema: REGISTRY_SCHEMA,
            name: name.into(),
            version: 0,
            biological_reference: ReferenceSummary {
                id: r.id.clone(),
                name: r.name.clone(),
                source_kind: r.source.kind.clone(),
                file_sha256: None,
            },
            circuit_hash: util::content_hash(&c).unwrap(),
            circuit: c,
            hardware: HardwareContext {
                device: dev.model().name.clone(),
                revision: "SIMULATED".into(),
                backend: "simulated".into(),
                simulated: true,
            },
            operating_conditions: OperatingConditions {
                time_scale: 1.0,
                clocks_hz: vec![],
                supply_v: 3.3,
                temperature_c: 25.0,
                autonull: true,
                mismatch_seeds: vec![seed],
            },
            calibration: None,
            resources: est,
            fidelity: FidelitySummary {
                biological: verdict.clone(),
                functional: verdict,
                heldout_metrics: Metrics::default(),
                thresholds: AcceptanceThresholds::default(),
                train_suite_hash: "t".into(),
                heldout_suite_hash: "h".into(),
                robustness_min_coincidence: None,
            },
            provenance: Provenance {
                ames_version: "test".into(),
                git_commit: None,
                seed,
                command: vec![],
                origin: "unit test".into(),
                parent: None,
            },
        }
    }

    #[test]
    fn versions_idempotence_and_rebuild() {
        let dir = tempfile::tempdir().unwrap();
        let reg = Registry::open(dir.path()).unwrap();
        let a = reg.register(record("n", 1)).unwrap();
        // Same content again: same id, no new version.
        assert_eq!(reg.register(record("n", 1)).unwrap(), a);
        let b = reg.register(record("n", 2)).unwrap();
        assert_ne!(a, b);
        let idx = reg.index().unwrap();
        let versions: Vec<u32> = idx.entries.iter().map(|e| e.version).collect();
        assert_eq!(versions, vec![1, 2]);
        assert_eq!(reg.get(&b).unwrap().record.version, 2);
        // A record whose circuit hash is wrong is refused.
        let mut bad = record("n", 3);
        bad.circuit_hash = "0".repeat(64);
        assert!(reg.register(bad).is_err());
        // The index can be rebuilt from the immutable records.
        std::fs::remove_file(dir.path().join("index.json")).unwrap();
        assert_eq!(reg.rebuild_index().unwrap().entries.len(), 2);
        assert!(reg.get("not-an-id").is_err());
    }
}
