// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Write the LUT-to-filter probe primaries (`routing::lut_filter_probe`):
//! chip 0 = the probe with each filter-input byte, chips 1-3 = Okika
//! `4osc_comp`. Usage: `cargo run --example lut_filter_probe -- OUT_DIR`.

use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{DigitalSignal, Io5Output, lut_filter_probe, primary_stream};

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
    // The same probe with IO5P on CAB1's comparator (the GainWaveComparator's).
    let mut all = comp.clone();
    all[0] = lut_filter_probe(&comp[0], &sonar1, 0x08).unwrap();
    let io = Io5Output::decode(&all[0]).unwrap();
    Io5Output {
        p: DigitalSignal::Comparator(1),
        ..io
    }
    .apply(&mut all[0])
    .unwrap();
    let path = format!("{out}/lutprobe_b6_08_io5p_cab1.ahf");
    std::fs::write(&path, primary_stream(&all).unwrap().to_ahf(false).unwrap()).unwrap();
    println!("{path}");
    // B6 = 10 with LUT variants (waveform data only): FPAA1's two 40 kHz
    // periods, only the first, none (mid-scale 0x80 throughout), and a
    // positive half-period step (samples 0-127 at FPAA1's peak code, the
    // rest mid-scale).
    let sonar_lut: Vec<u8> = (0..256)
        .map(|i| sonar1.get(0x10 + (i / 32) as u8, (i % 32) as u8).unwrap())
        .collect();
    let peak = *sonar_lut.iter().max().unwrap();
    let variants: [(&str, Vec<u8>); 4] = [
        ("two", sonar_lut.clone()),
        (
            "one",
            (0..256)
                .map(|i| if i < 50 { sonar_lut[i] } else { 0x80 })
                .collect(),
        ),
        ("none", vec![0x80; 256]),
        (
            "step",
            (0..256)
                .map(|i| if i < 128 { peak } else { 0x80 })
                .collect(),
        ),
    ];
    // Five whole periods over the 256 samples: a continuous sine at
    // Clock2 * 5 / 256 (39.06 kHz at the 2 MHz LUT clock), FPAA1's amplitude.
    let sine5: Vec<u8> = (0..256)
        .map(|i| {
            let v = 128.0 + 127.0 * (std::f64::consts::TAU * 5.0 * i as f64 / 256.0).sin();
            v.round().clamp(1.0, 255.0) as u8
        })
        .collect();
    let low = *sonar_lut.iter().min().unwrap();
    let mut variants = variants.to_vec();
    variants.push(("sine5", sine5));
    // The negative half-period step (FPAA1's lowest code), for an inverting
    // filter whose output is then positive.
    variants.push((
        "nstep",
        (0..256).map(|i| if i < 128 { low } else { 0x80 }).collect(),
    ));
    for (b6, (name, lut)) in [0x10u8, 0x08]
        .into_iter()
        .flat_map(|b6| variants.iter().cloned().map(move |v| (b6, v)))
    {
        let mut all = comp.clone();
        all[0] = lut_filter_probe(&comp[0], &sonar1, b6).unwrap();
        for (i, v) in lut.iter().enumerate() {
            all[0]
                .set(0x10 + (i / 32) as u8, (i % 32) as u8, *v)
                .unwrap();
        }
        let path = format!("{out}/lutprobe_b6_{b6:02X}_lut_{name}.ahf");
        std::fs::write(&path, primary_stream(&all).unwrap().to_ahf(false).unwrap()).unwrap();
        println!("{path}");
    }
}
