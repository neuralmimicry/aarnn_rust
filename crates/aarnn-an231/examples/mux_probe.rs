// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Write the comparator-input probes of 9 Dec 2026 (docs/an231/routing.md,
//! "Two measured outputs per chip"): chip 0 is composed from public layouts
//! over Okika `4osc_comp`'s banks 00-02, chips 1-3 are `4osc_comp`.
//!
//! - `muxA`: oscillators of distinct frequencies in CAB1-3, FPAASonar FPAA1's
//!   GainBilinearComparator in CAB4, IO5P = comparator 4. Probing CAB4's
//!   bank B bytes 29 and 6 then names each code's source by the frequency
//!   on IO5P (byte 6 turned out to be the comparator's input, byte 29 the
//!   filter's).
//! - `muxB`: the same with FPAA3's GainBilinearComparator in CAB1 and the
//!   oscillators in CAB2-4, IO5P = comparator 1 (bank 04 bytes 29 and 6).
//! - `muxD`: Okika's Comparator layout in CAB1 (input bank 03 byte 17) and
//!   the oscillators in CAB2-4, IO5P = comparator 1.
//! - `muxG`, `muxK`: two oscillators measured at once
//!   (`routing::two_oscillator_chip`): CAB2 on IO5P through comparator 1
//!   (GainBilinearComparator or Comparator), CAB3 on IO5N through
//!   comparator 4, each with retuned variants of one oscillator
//!   (capacitor-only updates from the base).
//! - `muxF`: comparator 1 on CAB4's op-amps (bank 03 byte 17 = 1C/1D) to
//!   read CAB4's filter output while its filter input (bank 0A byte 29) is
//!   probed.
//! - `muxP`: comparator 1 on CAB4's filter output and comparator 4 on the
//!   filter's input (a 40 kHz oscillator in CAB3), for timing the filter.
//!
//! Every oscillator runs on the 4 MHz Clock0: CAB1 40 kHz (synthesised),
//! CAB2 150 kHz, CAB3 80 kHz and CAB4 277 kHz (Okika `4osc` codes).
//!
//! Usage: `cargo run --example mux_probe -- OUT_DIR`.

use aarnn_an231::cam::SineOscillator;
use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{
    CabConfig, CabImage, CabLayout, ChipComposition, DigitalSignal, Io5Output, Source,
    primary_stream, two_oscillator_chip,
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
    let sonar3 = chips(&format!("{data}/okika_sonar_fpaa3.ahf")).remove(0);
    let comparator = cab(&comp[0], 1);
    let gbc1 = cab(&sonar3, 1);
    let gbc4 = cab(&sonar1, 4);
    let f40 = CabConfig::oscillator(SineOscillator::synthesize(40e3, 4e6).unwrap().caps);
    let (f80, f150, f277) = (cab(&osc[0], 1), cab(&osc[1], 1), cab(&osc[2], 1));
    std::fs::create_dir_all(&out).unwrap();
    let write = |name: &str, chip0: ConfigImage| {
        let mut all = comp.clone();
        all[0] = chip0;
        let path = format!("{out}/{name}.ahf");
        std::fs::write(&path, primary_stream(&all).unwrap().to_ahf(false).unwrap()).unwrap();
        println!("{path}");
    };
    let io5 = |c: &mut ChipComposition, p: u8, n: Option<u8>| {
        let io = Io5Output::decode(&c.base).unwrap();
        Io5Output {
            p: DigitalSignal::Comparator(p),
            n: n.map(DigitalSignal::Comparator).unwrap_or(io.n),
        }
        .apply(&mut c.base)
        .unwrap();
    };
    let build = |layouts: [&CabConfig; 4], p: u8, n: Option<u8>| {
        let mut c = ChipComposition::from_base(&comp[0]).unwrap();
        for (i, l) in layouts.into_iter().enumerate() {
            c.place(i as u8 + 1, l.clone()).unwrap();
        }
        io5(&mut c, p, n);
        let notes = c.notes();
        assert!(notes.is_empty(), "{notes:?}");
        c.image().unwrap()
    };
    write("muxA", build([&f40, &f150, &f80, &gbc4], 4, None));
    write("muxB", build([&gbc1, &f150, &f80, &f277], 1, None));
    write("muxD", build([&comparator, &f150, &f80, &f277], 1, None));
    // Two comparators on one chip, each with retuned variants of the CAB2
    // and CAB3 oscillators (capacitor-only updates from the base).
    let retunes = |name: &str, base: ConfigImage| {
        write(name, base.clone());
        for (cab, f) in [(2u8, 120e3), (2, 180e3), (3, 60e3), (3, 100e3)] {
            let osc = SineOscillator::synthesize(f, 4e6).unwrap();
            let mut img = base.clone();
            let bank = 0x03 + 2 * (cab - 1);
            for (i, c) in osc.caps.iter().enumerate() {
                img.set(bank, i as u8, *c).unwrap();
            }
            write(&format!("{name}_cab{cab}_{:.0}k", f / 1e3), img);
        }
    };
    let (p, n) = (f150.caps(), f80.caps());
    for (name, first) in [
        ("muxG", CabLayout::GainBilinearComparator),
        ("muxK", CabLayout::Comparator),
    ] {
        let chip = two_oscillator_chip(&comp[0], &sonar1, &sonar3, first, p, n).unwrap();
        retunes(name, chip.image().unwrap());
    }
    // F: comparator 1 reads CAB4's op-amps (A17 = 1C or 1D) to see CAB4's
    // filter output; comparator 4 reads CAB3.
    let mut f1 = comparator.clone();
    f1.set_input(0, 1, Source::Cab(4)).unwrap();
    let mut c4 = gbc4.clone();
    c4.set_input(0, 4, Source::Cab(3)).unwrap();
    write("muxF", build([&f1, &f150, &f80, &c4], 1, Some(4)));
    // P: the filter's output timed against its input. CAB3 = the 40 kHz
    // oscillator, CAB4 = FPAA1's GainBilinearComparator with its filter on
    // CAB3 (B29 = 1C) and its comparator on CAB3 (B6 = 08: the input, IO5N),
    // CAB1 = Okika's comparator on CAB4's second op-amp (A17 = 1D: the
    // filter's output, IO5P) with its threshold lowered (C1 = 20, as on
    // 9 Dec in window 1), CAB2 empty.
    let mut p1 = comparator.clone();
    let j = p1
        .layout
        .variable()
        .iter()
        .position(|(at, _)| *at == aarnn_an231::routing::At::A(17))
        .unwrap();
    p1.values[j] = Some(0x1D);
    let mut p4 = gbc4.clone();
    p4.set_input(0, 4, Source::Cab(3)).unwrap();
    p4.set_input(1, 4, Source::Cab(3)).unwrap();
    let mut c = ChipComposition::from_base(&comp[0]).unwrap();
    c.place(1, p1).unwrap();
    c.place(3, f40.clone()).unwrap();
    c.place(4, p4).unwrap();
    io5(&mut c, 1, Some(4));
    assert!(c.notes().is_empty(), "{:?}", c.notes());
    let mut img = c.image().unwrap();
    img.set(0x03, 1, 0x20).unwrap();
    write("muxP", img);
}
