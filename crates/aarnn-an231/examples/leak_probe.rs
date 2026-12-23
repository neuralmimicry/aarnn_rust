// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Write the slow-clock leak probes of 9 Dec 2026 (docs/an231/routing.md,
//! "The slow-clock leak, timed"): `muxP` (`examples/mux_probe.rs`) with the
//! filter's input oscillator in another CAB or with other codes, for clocks
//! where muxP's CAB3 oscillator stops (62.7 Hz).
//!
//! Every variant keeps muxP's readout: FPAA1's GainBilinearComparator in
//! CAB4 (FilterBilinear Cin 12, Cint 185, Cout 12), its comparator on the
//! oscillator (the filter's input, IO5N), and Okika's comparator in CAB1 on
//! CAB4's second op-amp (A17 = 1D, the filter's output, IO5P, C1 = 20).
//!
//! - `leakQ40`, `leakQ80`, `leakQ150`: the oscillator in CAB2 (the filter
//!   reads it with B29 = 18, the comparator with B6 = 40), with the
//!   synthesised 40 kHz codes (muxP's, which also ran CAB4's oscillator on
//!   62.7 Hz on 9 Dec), or Okika's 80 or 150 kHz codes; CAB3 empty.
//! - `leakP80`: muxP with Okika's 80 kHz codes in CAB3.
//!
//! Usage: `cargo run --example leak_probe -- OUT_DIR`.

use aarnn_an231::cam::SineOscillator;
use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{
    At, CabConfig, CabImage, ChipComposition, DigitalSignal, Io5Output, Source, primary_stream,
};

fn chips(path: &str) -> Vec<ConfigImage> {
    let text = std::fs::read_to_string(path).unwrap();
    let stream = ConfigStream::parse(&ahf_bytes(&text).unwrap()).unwrap();
    stream
        .frames
        .iter()
        .map(|f| ConfigImage::from_frame(f).unwrap())
        .collect()
}

fn cab(image: &ConfigImage, n: u8) -> CabConfig {
    CabConfig::identify(&CabImage::read(image, n).unwrap()).unwrap()
}

fn main() {
    let out = std::env::args().nth(1).expect("OUT_DIR");
    let data = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    let comp = chips(&format!("{data}/okika_4osc_comp.ahf"));
    let osc = chips(&format!("{data}/okika_4osc.ahf"));
    let sonar1 = chips(&format!("{data}/okika_sonar_fpaa1.ahf")).remove(0);
    let f40 = CabConfig::oscillator(SineOscillator::synthesize(40e3, 4e6).unwrap().caps);
    let (f80, f150) = (cab(&osc[0], 1), cab(&osc[1], 1));
    std::fs::create_dir_all(&out).unwrap();
    // Okika's comparator in CAB1 on CAB4's second op-amp (the filter's
    // output), threshold lowered to C1 = 20 below.
    let mut p1 = cab(&comp[0], 1);
    let j = p1
        .layout
        .variable()
        .iter()
        .position(|(at, _)| *at == At::A(17))
        .unwrap();
    p1.values[j] = Some(0x1D);
    let probe = |name: &str, osc_cab: u8, osc: &CabConfig| {
        let mut p4 = cab(&sonar1, 4);
        p4.set_input(0, 4, Source::Cab(osc_cab)).unwrap();
        p4.set_input(1, 4, Source::Cab(osc_cab)).unwrap();
        let mut c = ChipComposition::from_base(&comp[0]).unwrap();
        c.place(1, p1.clone()).unwrap();
        c.place(osc_cab, osc.clone()).unwrap();
        c.place(4, p4).unwrap();
        let io = Io5Output {
            p: DigitalSignal::Comparator(1),
            n: DigitalSignal::Comparator(4),
        };
        io.apply(&mut c.base).unwrap();
        assert!(c.notes().is_empty(), "{:?}", c.notes());
        let mut img = c.image().unwrap();
        img.set(0x03, 1, 0x20).unwrap();
        let mut all = comp.clone();
        all[0] = img;
        let path = format!("{out}/{name}.ahf");
        std::fs::write(&path, primary_stream(&all).unwrap().to_ahf(false).unwrap()).unwrap();
        println!("{path}");
    };
    probe("leakQ40", 2, &f40);
    probe("leakQ80", 2, &f80);
    probe("leakQ150", 2, &f150);
    probe("leakP80", 3, &f80);
    // The same construction with muxP's oscillator gives muxP itself.
    probe("leakP40", 3, &f40);
}
