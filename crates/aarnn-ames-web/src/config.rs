// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Configuration from the environment (contract variables first, then this
//! service's own tuning knobs).

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    ServiceAccess,
    Off,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub listen: SocketAddr,
    pub circuit_dir: PathBuf,
    pub results_dir: Option<PathBuf>,
    pub decision_logs: Vec<PathBuf>,
    /// The SPICE binary, or `None` when waveforms are disabled.
    pub spice: Option<String>,
    pub spice_timeout: Duration,
    pub auth: AuthMode,
    pub customers_api_base: Option<String>,
    pub customers_session_cookie: String,
    pub customers_timeout: Duration,
    pub customers_login_url: Option<String>,
    pub public_base_url: Option<String>,
    /// `""` at the root, else `/ames`-style (leading slash, no trailing).
    pub base_path: String,
    pub workers: usize,
    pub max_body_bytes: usize,
    pub max_fleet_body_bytes: usize,
    pub request_timeout: Duration,
    pub rescan: Duration,
    pub tail: Duration,
    pub state_dir: Option<PathBuf>,
    pub fpaa_slots_fallback: u32,
    pub rtt_threshold_ms: f64,
    pub pack_threshold: f64,
    pub unmet_window_s: f64,
    pub auth_cache_ttl: Duration,
    /// Autonomous discovery (`AMES_DISCOVERY*`; off by default).
    pub discovery: crate::discovery::DiscoveryConfig,
    /// Storage accounting and pressure pruning (`AMES_STORAGE_*`).
    pub storage: crate::storage::StorageConfig,
    /// Usefulness weights, PROPOSED (`AMES_USEFULNESS_WEIGHTS`).
    pub usefulness: crate::usefulness::Weights,
}

pub fn normalise_base(p: &str) -> Result<String, String> {
    let p = p.trim();
    if p.is_empty() || p == "/" {
        return Ok(String::new());
    }
    let p = format!("/{}", p.trim_matches('/'));
    if p.split('/').skip(1).all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    }) {
        Ok(p)
    } else {
        Err(format!("AMES_BASE_PATH '{p}' is not a simple path"))
    }
}

fn default_circuit_dir() -> PathBuf {
    aarnn_fpaa_orchestrator::circuit::default_dir()
        .unwrap_or_else(|| PathBuf::from("fpaa-circuits"))
}

fn default_state_dir() -> Option<PathBuf> {
    if let Some(state) = std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(state).join("aarnn").join("ames-web"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/state/aarnn/ames-web"))
}

impl Config {
    /// Defaults for a loopback development instance on `circuit_dir`.
    pub fn local(circuit_dir: PathBuf) -> Self {
        Self {
            listen: "127.0.0.1:8096".parse().expect("static address"),
            circuit_dir,
            results_dir: None,
            decision_logs: Vec::new(),
            spice: Some("ngspice".into()),
            spice_timeout: Duration::from_secs(60),
            auth: AuthMode::Off,
            customers_api_base: None,
            customers_session_cookie: "nm_customers_session_v2".into(),
            customers_timeout: Duration::from_millis(3000),
            customers_login_url: None,
            public_base_url: None,
            base_path: String::new(),
            workers: default_workers(),
            max_body_bytes: 1024 * 1024,
            max_fleet_body_bytes: 512 * 1024,
            request_timeout: Duration::from_secs(30),
            rescan: Duration::from_secs(30),
            tail: Duration::from_secs(2),
            state_dir: None,
            fpaa_slots_fallback: 4,
            rtt_threshold_ms: 5.0,
            pack_threshold: 0.85,
            unmet_window_s: 120.0,
            auth_cache_ttl: Duration::from_secs(10),
            discovery: crate::discovery::DiscoveryConfig::default(),
            storage: crate::storage::StorageConfig::default(),
            usefulness: crate::usefulness::Weights::default(),
        }
    }

    pub fn from_env() -> Result<Self, String> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let num = |k: &str, default: f64| -> Result<f64, String> {
            match var(k) {
                None => Ok(default),
                Some(v) => v
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|x| x.is_finite() && *x > 0.0)
                    .ok_or_else(|| format!("{k}={v} is not a positive number")),
            }
        };
        let mut c = Self::local(
            var("AMES_CIRCUIT_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(default_circuit_dir),
        );
        if let Some(l) = var("AMES_WEB_LISTEN") {
            c.listen = l.parse().map_err(|e| format!("AMES_WEB_LISTEN={l}: {e}"))?;
        }
        c.results_dir = var("AMES_RESULTS_DIR").map(PathBuf::from);
        c.decision_logs = var("AMES_DECISION_LOGS")
            .map(|v| {
                v.split([',', ':'])
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        c.spice = match var("AMES_SPICE") {
            Some(v) if v.eq_ignore_ascii_case("off") => None,
            Some(v) => Some(v),
            None => Some("ngspice".into()),
        };
        c.spice_timeout = Duration::from_secs_f64(num("AMES_SPICE_TIMEOUT_S", 60.0)?);
        c.auth = match var("AMES_AUTH_MODE")
            .as_deref()
            .map(str::to_ascii_lowercase)
        {
            None => AuthMode::ServiceAccess,
            Some(m) if m == "service_access" => AuthMode::ServiceAccess,
            Some(m) if m == "off" => AuthMode::Off,
            Some(m) => return Err(format!("AMES_AUTH_MODE={m}: use service_access or off")),
        };
        c.customers_api_base =
            var("AMES_CUSTOMERS_API_BASE").map(|v| v.trim_end_matches('/').to_string());
        if let Some(name) = var("AMES_CUSTOMERS_SESSION_COOKIE") {
            c.customers_session_cookie = name;
        }
        c.customers_timeout =
            Duration::from_secs_f64(num("AMES_CUSTOMERS_TIMEOUT_MS", 3000.0)? / 1000.0);
        c.customers_login_url = var("AMES_CUSTOMERS_LOGIN_URL");
        c.public_base_url = var("AMES_PUBLIC_BASE_URL");
        c.base_path = normalise_base(&var("AMES_BASE_PATH").unwrap_or_default())?;
        c.workers = num("AMES_WEB_WORKERS", default_workers() as f64)? as usize;
        c.max_body_bytes = num("AMES_MAX_BODY_BYTES", c.max_body_bytes as f64)? as usize;
        c.request_timeout = Duration::from_secs_f64(num("AMES_REQUEST_TIMEOUT_S", 30.0)?);
        c.rescan = Duration::from_secs_f64(num("AMES_RESCAN_S", 30.0)?);
        c.tail = Duration::from_secs_f64(num("AMES_TAIL_S", 2.0)?);
        c.state_dir = match var("AMES_STATE_DIR") {
            Some(v) if v.eq_ignore_ascii_case("off") => None,
            Some(v) => Some(PathBuf::from(v)),
            None => default_state_dir(),
        };
        c.fpaa_slots_fallback = num("AMES_FPAA_SLOTS", 4.0)? as u32;
        c.rtt_threshold_ms = num("AMES_FPAA_RTT_THRESHOLD_MS", 5.0)?;
        c.pack_threshold = num("AMES_FPAA_PACK_THRESHOLD", 0.85)?.min(1.0);
        c.unmet_window_s = match var("AMES_FPAA_UNMET_WINDOW_S") {
            Some(v) => v
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|x| x.is_finite() && *x >= 0.0)
                .ok_or_else(|| format!("AMES_FPAA_UNMET_WINDOW_S={v} is not a number >= 0"))?,
            None => 120.0,
        };
        c.auth_cache_ttl = Duration::from_secs_f64(num("AMES_AUTH_CACHE_S", 10.0)?);
        c.discovery = crate::discovery::DiscoveryConfig::from_env(c.state_dir.as_deref())?;
        c.storage = crate::storage::StorageConfig::from_env()?;
        if let Some(v) = var("AMES_USEFULNESS_WEIGHTS") {
            c.usefulness = crate::usefulness::Weights::parse(&v)
                .map_err(|e| format!("AMES_USEFULNESS_WEIGHTS: {e}"))?;
        }
        c.discovery.weights = c.usefulness;
        c.validate()?;
        Ok(c)
    }

    /// Refuse unsafe combinations.
    pub fn validate(&self) -> Result<(), String> {
        if self.auth == AuthMode::Off && !self.listen.ip().is_loopback() {
            return Err(format!(
                "AMES_AUTH_MODE=off is allowed only on a loopback address, not {}",
                self.listen
            ));
        }
        Ok(())
    }
}

/// About half the cores, at least one.
pub fn default_workers() -> usize {
    std::thread::available_parallelism()
        .map(|n| (n.get() / 2).max(1))
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_off_only_on_loopback() {
        let mut c = Config::local(PathBuf::from("/tmp"));
        assert!(c.validate().is_ok());
        c.listen = "0.0.0.0:8096".parse().unwrap();
        assert!(c.validate().is_err());
        c.auth = AuthMode::ServiceAccess;
        assert!(c.validate().is_ok());
        c.listen = "[::1]:8096".parse().unwrap();
        c.auth = AuthMode::Off;
        assert!(c.validate().is_ok());
    }

    #[test]
    fn base_paths() {
        assert_eq!(normalise_base("/").unwrap(), "");
        assert_eq!(normalise_base("").unwrap(), "");
        assert_eq!(normalise_base("/ames").unwrap(), "/ames");
        assert_eq!(normalise_base("ames/").unwrap(), "/ames");
        assert!(normalise_base("/a/../b").is_err());
        assert!(normalise_base("/a b").is_err());
    }
}
