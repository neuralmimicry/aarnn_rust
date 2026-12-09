// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Write the band-pass biquad probe of 9 Dec 2026 (`routing::biquad_probe`):
//! chip 0 = an oscillator in CAB2, FPAASonar's FilterBiquad in CAB3 reading
//! it (gain 1), comparator 1 (CAB1) reading the band pass on IO5P and
//! comparator 4 (CAB4) reading the oscillator directly on IO5N, as an
//! amplitude reference; chips 1-3 = Okika `4osc_comp`. One file per
//! oscillator frequency (capacitor-only updates between them).
//!
//! Usage: `cargo run --example biquad_probe -- OUT_DIR`.

use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{biquad_probe, primary_stream};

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
    let sonar3 = chips(&format!("{data}/okika_sonar_fpaa3.ahf")).remove(0);
    std::fs::create_dir_all(&out).unwrap();
    for khz in [
        16u32, 20, 25, 30, 35, 40, 45, 50, 55, 60, 70, 80, 90, 100, 120,
    ] {
        let mut all = comp.clone();
        all[0] = biquad_probe(&comp[0], &sonar1, &sonar3, f64::from(khz) * 1e3, 4e6).unwrap();
        let path = format!("{out}/bq_f{khz:03}k.ahf");
        std::fs::write(&path, primary_stream(&all).unwrap().to_ahf(false).unwrap()).unwrap();
        println!("{path}");
        // The same with comparator 4 on the oscillator's other op-amp (CAB4
        // bank B byte 6 = 80 instead of 40), to tell which op-amp's
        // amplitude the biquad's input follows.
        let mut r = all.clone();
        r[0].set(0x0A, 6, 0x80).unwrap();
        let path = format!("{out}/bqr_f{khz:03}k.ahf");
        std::fs::write(&path, primary_stream(&r).unwrap().to_ahf(false).unwrap()).unwrap();
        println!("{path}");
        // The same with comparator 1 on the biquad's other op-amp (CAB1 bank
        // B byte 6 = 10 instead of FPAA3's 20).
        all[0].set(0x04, 6, 0x10).unwrap();
        let path = format!("{out}/bqo_f{khz:03}k.ahf");
        std::fs::write(&path, primary_stream(&all).unwrap().to_ahf(false).unwrap()).unwrap();
        println!("{path}");
    }
}
