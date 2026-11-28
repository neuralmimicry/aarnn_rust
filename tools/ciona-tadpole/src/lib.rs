// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! *Ciona intestinalis* tadpole larva tools: the Ryan et al. (2016) connectome
//! converter (`ciona-connectome`) and, with the `sim` feature, the MuJoCo
//! closed-loop and contract tools (`ciona-sim`). See
//! docs/connectome-explorer/ciona-tadpole.md.

#[cfg(feature = "sim")]
pub mod battery;
#[cfg(feature = "sim")]
pub mod closed_loop;
pub mod dataset;
#[cfg(feature = "sim")]
pub mod net;
pub mod sparse;
#[cfg(feature = "sim")]
pub mod suite;
pub mod xlsx;

/// SHA-256 of a file, hex.
pub fn sha256_file(path: &std::path::Path) -> Result<String, String> {
    use sha2::Digest;
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(hex::encode(sha2::Sha256::digest(&bytes)))
}

/// Write JSON atomically (temporary file, then rename).
pub fn write_json(path: &std::path::Path, value: &serde_json::Value) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())? + "\n";
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}
