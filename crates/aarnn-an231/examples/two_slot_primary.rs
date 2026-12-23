// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Write the two-slot Pi.Ka primary (`routing::two_slot_primary`): on each of
//! the four chips, over that chip's Okika `4osc_comp` banks 00-02,
//! FPAASonar FPAA3's GainBilinearComparator in CAB1 reads an oscillator in
//! CAB2 (IO5P) and FPAASonar FPAA1's in CAB4 reads an oscillator in CAB3
//! (IO5N). The oscillators carry Okika's `4osc` 150 kHz (CAB2) and 80 kHz
//! (CAB3) codes on the 4 MHz Clock0, so chip 0 is `muxG` of
//! `examples/mux_probe.rs`. `pika serve` then offers eight measured slots.
//!
//! Usage: `cargo run --example two_slot_primary -- OUT.ahf`. The committed
//! copy is `tests/data/two_slot_primary.ahf` (checked by
//! `tests/two_slots.rs`).

use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{CabConfig, CabImage, two_slot_primary};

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
    let out = std::env::args().nth(1).expect("OUT.ahf");
    let data = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    let comp = chips(&format!("{data}/okika_4osc_comp.ahf"));
    let osc = chips(&format!("{data}/okika_4osc.ahf"));
    let sonar1 = chips(&format!("{data}/okika_sonar_fpaa1.ahf")).remove(0);
    let sonar3 = chips(&format!("{data}/okika_sonar_fpaa3.ahf")).remove(0);
    let caps = |chip: usize| {
        CabConfig::identify(&CabImage::read(&osc[chip], 1).unwrap())
            .unwrap()
            .caps()
    };
    let (f150, f80) = (caps(1), caps(0));
    let stream = two_slot_primary(&comp, &sonar1, &sonar3, &[(f150, f80); 4]).unwrap();
    std::fs::write(&out, stream.to_ahf(false).unwrap()).unwrap();
    println!("{out}");
}
