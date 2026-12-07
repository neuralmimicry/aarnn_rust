// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Write the LUT-to-filter probe primaries (`routing::lut_filter_probe`):
//! chip 0 = the probe with each filter-input byte, chips 1-3 = Okika
//! `4osc_comp`. Usage: `cargo run --example lut_filter_probe -- OUT_DIR`.

use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{lut_filter_probe, primary_stream};

fn chips(path: &str) -> Vec<ConfigImage> {
    let text = std::fs::read_to_string(path).unwrap();
    let stream = ConfigStream::parse(&ahf_bytes(&text).unwrap()).unwrap();
    stream
        .frames
        .iter()
        .map(|f| ConfigImage::from_frame(f).unwrap())
        .collect()
}

fn main() {
    let out = std::env::args().nth(1).expect("OUT_DIR");
    let data = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    let comp = chips(&format!("{data}/okika_4osc_comp.ahf"));
    let sonar1 = chips(&format!("{data}/okika_sonar_fpaa1.ahf")).remove(0);
    std::fs::create_dir_all(&out).unwrap();
    for b6 in [0x08u8, 0x00, 0x01, 0x02, 0x04, 0x10, 0x20, 0x40, 0x80] {
        let mut all = comp.clone();
        all[0] = lut_filter_probe(&comp[0], &sonar1, b6).unwrap();
        let ahf = primary_stream(&all).unwrap().to_ahf(false).unwrap();
        let path = format!("{out}/lutprobe_b6_{b6:02X}.ahf");
        std::fs::write(&path, ahf).unwrap();
        println!("{path}");
    }
}
