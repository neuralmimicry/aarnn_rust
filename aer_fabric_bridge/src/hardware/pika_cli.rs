// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The Pi.Ka through the `pika` tool (crates/aarnn-an231), run as a
//! subprocess so this crate keeps building on its own.

use std::path::Path;

use anyhow::Context;
use tokio::process::Command;

/// Status pins as reported by `pika status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub struct PikaStatus {
    pub cfgflg_b: bool,
    pub activate: bool,
    pub err_b: bool,
    pub reset_b: bool,
}

impl PikaStatus {
    /// Out of reset, clocked (ERR_B high) and configured (ACTIVATE high).
    pub fn ready(&self) -> bool {
        self.reset_b && self.err_b && self.activate
    }
}

pub fn parse_status(json: &str) -> anyhow::Result<PikaStatus> {
    serde_json::from_str(json.trim()).context("parsing `pika status` output")
}

pub async fn status(cli: &str) -> anyhow::Result<PikaStatus> {
    let out = Command::new(cli)
        .arg("status")
        .output()
        .await
        .with_context(|| format!("running {cli} status"))?;
    if !out.status.success() {
        anyhow::bail!(
            "{cli} status failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    parse_status(&String::from_utf8_lossy(&out.stdout))
}

/// Primary-configure every chip from one .ahf (`pika program`).
pub async fn program(cli: &str, ahf: &Path) -> anyhow::Result<String> {
    let out = Command::new(cli)
        .arg("program")
        .arg(ahf)
        .output()
        .await
        .with_context(|| format!("running {cli} program"))?;
    if !out.status.success() {
        anyhow::bail!(
            "{cli} program {} failed: {}",
            ahf.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_needs_reset_released_clock_and_configuration() {
        let s = parse_status(r#"{"cfgflg_b":true,"activate":true,"err_b":true,"reset_b":true}"#)
            .unwrap();
        assert!(s.ready());
        let held =
            parse_status(r#"{"cfgflg_b":true,"activate":false,"err_b":false,"reset_b":false}"#)
                .unwrap();
        assert!(!held.ready());
        assert!(parse_status("not json").is_err());
    }
}
