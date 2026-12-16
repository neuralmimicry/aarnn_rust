// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `/etc/neuralmimicry/nm-gpu.toml`.
//!
//! ```toml
//! # Extra VRAM to keep free for Gail beyond what its servers hold now, for
//! # example the growth of a planned model rotation.
//! gail_reserve_mib = 0
//! # REQUIRED on every host with a GPU: VRAM that is Gail's whether or not its
//! # servers run now (after a reboot, during a rotation, while it fails over
//! # to the CPU): max(floor - Gail resident, 0) is reserved. Unset means no
//! # GPU is spare; hosts without Gail set 0 explicitly (0 on a GPU where
//! # Gail runs or ran recently is not spare). Per GPU (UUID or
//! # index) in a [gail_floor_mib_by_gpu] table instead, which must name
//! # every GPU and only detected ones.
//! gail_floor_mib = 9000
//! # Headroom left free on top of every reservation.
//! margin_mib = 1024
//! # A GPU busier than this (mean of the utilisation samples) is not spare.
//! max_util_pct = 80
//! # Purposes, GPU UUIDs or indices that must never be handed out; "*" denies all.
//! deny = []
//! # A llama-server started with --fit sizes itself to the VRAM free at its
//! # next start, so by default such a GPU is never spare. Override only when
//! # Gail's fit target already accounts for the other users.
//! allow_with_fit = false
//! ```
//!
//! A missing file means the defaults. A file that exists but cannot be read
//! or parsed makes every decision "not spare": the configured reservation
//! might be larger than the defaults, and Gail keeps priority.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Policy settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Planned extra VRAM for Gail beyond its servers' current residency.
    pub gail_reserve_mib: u64,
    /// VRAM that stays Gail's on every GPU whether or not its servers run:
    /// `max(floor - Gail resident, 0)` is reserved. `None` (unset, also when
    /// the file is missing) makes no GPU spare: hosts without Gail set 0.
    /// 0 on a GPU where Gail is resident or remembered is not spare either.
    pub gail_floor_mib: Option<u64>,
    /// Per-GPU floors (key: UUID or index). When non-empty it replaces
    /// `gail_floor_mib` and must name every detected GPU and only those.
    pub gail_floor_mib_by_gpu: BTreeMap<String, u64>,
    /// Headroom kept free on top of all reservations.
    pub margin_mib: u64,
    /// Utilisation (percent) above which a GPU is not spare.
    pub max_util_pct: u32,
    /// Purposes, GPU UUIDs or indices that are never spare; `"*"` denies all.
    pub deny: Vec<String>,
    /// Allow handing out a GPU whose llama-server runs with `--fit`.
    pub allow_with_fit: bool,
    /// A compute process is Gail's when its name or command line contains
    /// one of these (llama.cpp servers, ollama and Gail's training jobs).
    /// Any `llama-server*` or `ollama*` program is Gail's regardless.
    pub gail_process_match: Vec<String>,
    /// Utilisation samples per decision.
    pub util_samples: u32,
    /// Milliseconds between utilisation samples.
    pub util_interval_ms: u64,
    /// For how long Gail's last-seen VRAM stays reserved after its servers
    /// disappear (a model rotation restarts them).
    pub gail_memory_secs: u64,
    /// Used VRAM not accounted for by the listed compute processes above
    /// which a GPU is not spare (their owners are invisible: another pid or
    /// cgroup namespace, a container).
    pub max_unaccounted_mib: u64,
    /// For how long a release request blocks new grants on its GPU (unless
    /// Gail is resident again first); at most 600.
    pub release_hold_secs: u64,
}

impl Config {
    /// Gail's floor on the GPU (`index`, `uuid`), or why it is not known:
    /// unset, or a per-GPU table without an entry for this GPU (a mistyped
    /// UUID must not fall back to the global floor).
    pub fn gail_floor_for(&self, index: u32, uuid: &str) -> Result<u64, String> {
        if self.gail_floor_mib_by_gpu.is_empty() {
            return self.gail_floor_mib.ok_or_else(|| {
                "gail_floor_mib not configured; set 0 explicitly on hosts without Gail".to_string()
            });
        }
        self.gail_floor_mib_by_gpu
            .get(uuid)
            .or_else(|| self.gail_floor_mib_by_gpu.get(&index.to_string()))
            .copied()
            .ok_or_else(|| format!("gail_floor_mib_by_gpu has no entry for GPU {index} ({uuid})"))
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            gail_reserve_mib: 0,
            gail_floor_mib: None,
            gail_floor_mib_by_gpu: BTreeMap::new(),
            margin_mib: 1024,
            max_util_pct: 80,
            deny: Vec::new(),
            allow_with_fit: false,
            gail_process_match: vec![
                "llama-server".to_string(),
                "ollama".to_string(),
                "gail-qlora".to_string(),
                "gail-train".to_string(),
            ],
            util_samples: 3,
            util_interval_ms: 200,
            gail_memory_secs: 900,
            max_unaccounted_mib: 1024,
            release_hold_secs: 600,
        }
    }
}

/// Where the configuration came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConfigStatus {
    /// No file: defaults apply.
    Defaults { path: String },
    /// Loaded from the file.
    Loaded { path: String },
    /// The file exists but could not be read or parsed; nothing is spare.
    Invalid { path: String, error: String },
}

impl ConfigStatus {
    /// The error that blocks every decision, if any.
    pub fn blocking_error(&self) -> Option<String> {
        match self {
            Self::Invalid { path, error } => Some(format!("configuration {path}: {error}")),
            _ => None,
        }
    }
}

/// Load the configuration at `path`.
pub fn load(path: &Path) -> (Config, ConfigStatus) {
    let shown = path.display().to_string();
    match std::fs::read_to_string(path) {
        Ok(text) => match parse(&text) {
            Ok(config) => (config, ConfigStatus::Loaded { path: shown }),
            Err(error) => (
                Config::default(),
                ConfigStatus::Invalid { path: shown, error },
            ),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            (Config::default(), ConfigStatus::Defaults { path: shown })
        }
        Err(error) => (
            Config::default(),
            ConfigStatus::Invalid {
                path: shown,
                error: format!("cannot be read: {error}"),
            },
        ),
    }
}

/// Parse configuration text.
pub fn parse(text: &str) -> Result<Config, String> {
    let config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
    if config.release_hold_secs > 600 {
        return Err(format!(
            "release_hold_secs must be at most 600 (requests are kept 10 minutes), not {}",
            config.release_hold_secs
        ));
    }
    if config.max_util_pct > 100 {
        return Err(format!(
            "max_util_pct must be at most 100, not {}",
            config.max_util_pct
        ));
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_file_is_the_defaults() {
        assert_eq!(parse("").unwrap(), Config::default());
    }

    #[test]
    fn the_documented_keys_parse() {
        let config = parse(
            "gail_reserve_mib = 2048\nmargin_mib = 512\nmax_util_pct = 50\ndeny = [\"webots\", \"GPU-x\"]\nallow_with_fit = true\n",
        )
        .unwrap();
        assert_eq!(config.gail_reserve_mib, 2048);
        assert_eq!(config.margin_mib, 512);
        assert_eq!(config.max_util_pct, 50);
        assert_eq!(config.deny, vec!["webots", "GPU-x"]);
        assert!(config.allow_with_fit);
        assert_eq!(
            config.gail_process_match,
            Config::default().gail_process_match
        );
    }

    #[test]
    fn the_shipped_example_is_the_defaults() {
        let example = include_str!("../packaging/nm-gpu.toml.example");
        assert_eq!(parse(example).unwrap(), Config::default());
    }

    #[test]
    fn a_typo_or_bad_value_is_an_error() {
        assert!(parse("margin_mb = 10").is_err());
        assert!(parse("max_util_pct = 101").is_err());
        assert!(parse("margin_mib = -1").is_err());
    }

    #[test]
    fn a_missing_file_is_defaults_and_an_unparsable_one_blocks() {
        let dir = std::env::temp_dir().join(format!("nm-gpu-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let missing = dir.join("absent.toml");
        let (_, status) = load(&missing);
        assert!(matches!(status, ConfigStatus::Defaults { .. }));
        assert!(status.blocking_error().is_none());
        let bad = dir.join("bad.toml");
        std::fs::write(&bad, "margin_mib = \"lots\"").unwrap();
        let (_, status) = load(&bad);
        assert!(status.blocking_error().is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
