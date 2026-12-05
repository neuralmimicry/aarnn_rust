// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
use async_trait::async_trait;

#[derive(Debug, Clone)]
pub struct GpioEdge {
    pub line: String,
    pub rising: bool,
    pub timestamp_ns: u64,
}

#[async_trait]
pub trait GpioBackend: Send + Sync {
    async fn emit_pulse(&self, line: &str, pulse_width_ns: u32, value: u32) -> anyhow::Result<()>;
    async fn read_edges(&self) -> anyhow::Result<Vec<GpioEdge>>;

    /// The line offset `emit_pulse(line, ..)` would drive, if it can be told
    /// without driving anything. The default reads it from the spec alone
    /// (see [`line_spec_offset`]); backends with aliases or name lookups
    /// override it with their own resolution.
    fn line_offset(&self, line: &str) -> Option<u32> {
        line_spec_offset(line)
    }
}

/// The offset a line spec names by itself: a bare number (`16`), a
/// `chip:offset` pair (`gpiochip0:16`, `/dev/gpiochip0:16`, `:16`) or a
/// Broadcom pin name (`BCM16`, `GPIO16`, `GPIO_16`, `bcm-16`; any case).
pub fn line_spec_offset(spec: &str) -> Option<u32> {
    let spec = spec.trim();
    if spec.is_empty() {
        return None;
    }
    if let Ok(offset) = spec.parse::<u32>() {
        return Some(offset);
    }
    if let Some((_, offset)) = spec.rsplit_once(':')
        && let Ok(offset) = offset.trim().parse::<u32>()
    {
        return Some(offset);
    }
    let upper = spec.to_ascii_uppercase();
    ["BCM", "GPIO"].iter().find_map(|prefix| {
        let digits = upper
            .strip_prefix(prefix)?
            .trim_start_matches(['_', '-', ' ']);
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            digits.parse().ok()
        } else {
            None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::line_spec_offset;

    #[test]
    fn line_specs_name_their_offsets() {
        for spec in [
            "16",
            " 16 ",
            "gpiochip0:16",
            "/dev/gpiochip0:16",
            ":16",
            "BCM16",
            "bcm_16",
            "GPIO16",
            "gpio-16",
        ] {
            assert_eq!(line_spec_offset(spec), Some(16), "{spec}");
        }
        for spec in [
            "",
            "FPAA0_IO5P",
            "GPIO_FPAA0_IO5P",
            "GPIO",
            "BCM16A",
            "stim",
        ] {
            assert_eq!(line_spec_offset(spec), None, "{spec}");
        }
    }
}
