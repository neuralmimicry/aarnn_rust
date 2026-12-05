// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The decoded structures in `routing` against every public design: Okika's
//! five Pi.Ka samples (MIT-0) and FPAASonar's five primaries (MIT). Each chip
//! is split into decoded structures and rebuilt byte for byte; the CAM models
//! reproduce the designs' capacitor codes and stated parameters.

use aarnn_an231::cam::{SineOscillator, cab_bank_a};
use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{
    BandPassBiquad, BilinearFilter, CabConfig, CabImage, CabLayout, ChipClocks, ChipDecode,
    DigitalSignal, InvertingGain, Io5Output, PeriodicWave, Source,
};

const OKIKA: [&str; 5] = [
    "okika_4osc.ahf",
    "okika_4osc_dig.ahf",
    "okika_4osc_comp.ahf",
    "okika_4osc_sq.ahf",
    "okika_4osc_sawsq.ahf",
];
const SONAR: [&str; 5] = [
    "okika_sonar_fpaa1.ahf",
    "okika_sonar_fpaa2.ahf",
    "okika_sonar_fpaa3.ahf",
    "okika_sonar_fpaa4.ahf",
    "okika_sonar_fpaa5.ahf",
];

fn data(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn chips(name: &str) -> Vec<ConfigImage> {
    let raw = ahf_bytes(&data(name)).unwrap();
    let stream = ConfigStream::parse(&raw).unwrap();
    assert_eq!(stream.to_bytes().unwrap(), raw, "{name} round-trips");
    stream
        .frames
        .iter()
        .map(|f| ConfigImage::from_frame(f).unwrap())
        .collect()
}

fn all_chips() -> Vec<(String, ConfigImage)> {
    OKIKA
        .iter()
        .chain(&SONAR)
        .flat_map(|n| {
            chips(n)
                .into_iter()
                .enumerate()
                .map(move |(i, c)| (format!("{n}#{i}"), c))
        })
        .collect()
}

fn cab(image: &ConfigImage, n: u8) -> CabConfig {
    CabConfig::identify(&CabImage::read(image, n).unwrap()).expect("a known layout")
}

#[test]
fn every_chip_rebuilds_byte_for_byte_from_decoded_structures() {
    let mut total = (0, 0);
    for (name, image) in all_chips() {
        let d = ChipDecode::decode(&image).unwrap();
        assert!(
            d.raw_cabs.iter().all(Option::is_none),
            "{name}: every CAB matches a layout"
        );
        assert_eq!(d.image().unwrap(), image, "{name}");
        let (dec, opq) = d.coverage();
        assert_eq!(
            dec + opq,
            image.defined(),
            "{name}: coverage counts every byte"
        );
        total = (total.0 + dec, total.1 + opq);
    }
    // Most written bytes sit in decoded structures (3316 of 3734); the rest
    // are bank 00 bytes 12-16 and the IO routing of banks 01-02.
    let share = total.0 as f64 / (total.0 + total.1) as f64;
    assert!(share > 0.85, "decoded {} opaque {}", total.0, total.1);
}

#[test]
fn layouts_relocate_between_cabs() {
    // Okika moved the oscillator from CAB1 (4osc) to CAB4 (4osc_comp)
    // without changing a byte.
    let osc = cab(&chips("okika_4osc.ahf")[0], 1);
    let moved = cab(&chips("okika_4osc_comp.ahf")[0], 4);
    assert_eq!(osc.layout, CabLayout::OscillatorSine);
    assert_eq!(osc, moved);
    // The sonar swaps CAB1 and CAB4 between FPAA1 and FPAA3; only the input
    // selects differ.
    let f1 = chips("okika_sonar_fpaa1.ahf").remove(0);
    let f3 = chips("okika_sonar_fpaa3.ahf").remove(0);
    let (a, b) = (cab(&f1, 4), cab(&f3, 1));
    assert_eq!(a.layout, CabLayout::GainBilinearComparator);
    assert_eq!(a.caps(), b.caps());
    assert_eq!(a.input_source(0, 4), Some(Source::Cab(1)));
    assert_eq!(b.input_source(0, 1), Some(Source::Cab(4)));
    assert_eq!(a.input_source(1, 4), Some(Source::Cab(3)));
    assert_eq!(b.input_source(1, 1), Some(Source::Cab(3)));
    // Re-pointing FPAA1's CAB4 config for CAB1 gives FPAA3's CAB1 bytes,
    // apart from capacitor 0, which the exporter wrote in one and not the
    // other (unused, reset value 0).
    let mut relocated = a.clone();
    relocated.set_input(0, 1, Source::Cab(4)).unwrap();
    relocated.set_input(1, 1, Source::Cab(3)).unwrap();
    let (mut x, mut y) = (relocated.image(), b.image());
    x.a[0] = None;
    y.a[0] = None;
    assert_eq!(x, y);
    // The first band pass follows the bilinear filter: CAB2 reads CAB4 in
    // FPAA1 and CAB1 in FPAA3; CAB3 reads CAB2 in both.
    assert_eq!(cab(&f1, 2).input_source(0, 2), Some(Source::Cab(4)));
    assert_eq!(cab(&f3, 2).input_source(0, 2), Some(Source::Cab(1)));
    assert_eq!(cab(&f1, 3).input_source(0, 3), Some(Source::Cab(2)));
    assert_eq!(cab(&f3, 3).input_source(0, 3), Some(Source::Cab(2)));
}

#[test]
fn clock_tree_matches_the_generated_tables() {
    // FPAASonar ApiCode.c: Clock0..5 divisors 4, 1, 8, 64, 1, 1 at 16 MHz,
    // SYS1 = SYS2 = 1.
    for image in SONAR.iter().flat_map(|n| chips(n)) {
        let c = ChipClocks::decode(&image);
        let div: Vec<u32> = c.dividers.iter().map(|&d| ChipClocks::divisor(d)).collect();
        assert_eq!(div, vec![4, 1, 8, 64, 1, 1]);
        assert_eq!(c.clock_hz(16e6, 2), Some(2e6));
        assert_eq!(c.power_ups, 0x1D, "master + Clock0..2");
        assert!(c.analog_powered() && c.vmr_powered());
        assert_eq!(c.clock_powered(3), Some(false));
    }
    // 4osc_dig sets Clock0 per chip; the measured IO5P frequencies were
    // 80 / 149 / 269 / 454 kHz.
    let hz: Vec<f64> = chips("okika_4osc_dig.ahf")
        .iter()
        .map(|i| ChipClocks::decode(i).clock_hz(16e6, 0).unwrap())
        .collect();
    for (model, measured) in hz.iter().zip([80e3, 149e3, 269e3, 454e3]) {
        assert!(
            (model / measured - 1.0).abs() < 0.04,
            "{model} vs {measured}"
        );
    }
    // Rebuilding bank 00 from the fields gives the same bytes.
    for (name, image) in all_chips() {
        let c = ChipClocks::decode(&image);
        let mut out = ConfigImage::default();
        c.apply(&mut out).unwrap();
        for (byte, value) in c.bytes() {
            assert_eq!(image.get(0, byte).unwrap_or(0), value, "{name} byte {byte}");
            assert_eq!(out.get(0, byte), Some(value));
        }
    }
}

#[test]
fn cab_clock_select_matches_the_clock_each_cam_needs() {
    // OscillatorTriSqr: chips 0-2 on Clock0 (4 MHz); chip 3 on Clock1
    // (16 MHz), and its frequency fits the others' only with that x4.
    let sq = chips("okika_4osc_sq.ahf");
    let clocks: Vec<u8> = sq.iter().map(|i| cab(i, 1).clock()).collect();
    assert_eq!(clocks, vec![0, 0, 0, 1]);
    let c = ChipClocks::decode(&sq[3]);
    assert_eq!(c.clock_hz(16e6, 1), Some(16e6));
    assert_eq!(c.clock_powered(1), Some(true));
    // Measured 80 / 147 / 282 / 459 kHz vs f_clk (C6 + C7) / (C4 + C5):
    // one constant (0.149, within 8 %) only if chip 3 runs at 16 MHz; at
    // 4 MHz its constant would be 4x the others'.
    let k: Vec<f64> = sq
        .iter()
        .zip([80e3, 147e3, 282e3, 459e3])
        .map(|(i, f)| {
            let caps = cab(i, 1).caps().map(f64::from);
            let f_clk = ChipClocks::decode(i)
                .clock_hz(16e6, usize::from(cab(i, 1).clock()))
                .unwrap();
            f / (f_clk * (caps[6] + caps[7]) / (caps[4] + caps[5]))
        })
        .collect();
    let mean = k.iter().sum::<f64>() / 4.0;
    assert!(k.iter().all(|x| (x / mean - 1.0).abs() < 0.08), "{k:?}");
    assert!(4.0 * k[3] / (k[0] + k[1] + k[2]) * 3.0 > 3.5);
    // The sonar's PeriodicWave CAB runs on Clock2 (2 MHz): 50 LUT samples per
    // 40 kHz period.
    let f1 = chips("okika_sonar_fpaa1.ahf").remove(0);
    assert_eq!(cab(&f1, 1).clock(), 2);
    assert_eq!(cab(&f1, 4).clock(), 0);
}

#[test]
fn sonar_filters_reproduce_their_design() {
    let f1 = chips("okika_sonar_fpaa1.ahf").remove(0);
    // FilterBilinear1 (CAB4): 40 kHz, gain 1, Clock0 = 4 MHz.
    let caps = cab(&f1, 4).caps();
    let lp = BilinearFilter::from_caps(&caps);
    assert_eq!((lp.cin, lp.cint, lp.cout), (12, 185, 12));
    assert!((lp.corner_hz(4e6) / 40e3 - 1.0).abs() < 0.001);
    assert_eq!(BilinearFilter::synthesize(40e3, 1.0, 4e6).unwrap(), lp);
    // tau of the analogue prototype: (2 Cint + Cout) / (2 Cout f_clk)
    assert!((lp.tau_s(4e6) - 382.0 / (24.0 * 4e6)).abs() < 1e-12);
    // GainInv2 (slicer level) 0.6 and GainInv1 (LNA) 15.
    assert_eq!(InvertingGain::from_caps(&caps).gain(), 0.6);
    let g1 = InvertingGain::from_caps(&cab(&f1, 1).caps());
    assert_eq!(g1.gain(), 15.0);
    assert_eq!(InvertingGain::synthesize(15.0).unwrap(), g1);
    for (byte, code) in g1.writes() {
        assert_eq!(cab(&f1, 1).caps()[usize::from(byte)], code);
    }
    // Both band passes: 40.9 kHz, Q 0.69, gain 10 (sonar: 40 kHz, Q 0.707).
    for n in [2, 3] {
        let bq = BandPassBiquad::from_caps(&cab(&f1, n).caps());
        assert!((bq.center_hz(4e6) / 40e3 - 1.0).abs() < 0.03);
        assert!((bq.q() / 0.707 - 1.0).abs() < 0.03);
        assert_eq!(bq.gain(), 10.0);
    }
}

#[test]
fn periodic_wave_rebuilds_the_sonar_lut() {
    let samples: Vec<f64> = data("okika_sonar_40k.csv")
        .lines()
        .map(|l| l.trim().parse().unwrap())
        .collect();
    let wave = PeriodicWave::from_samples(&samples);
    assert_eq!(wave.cout, 0x55);
    for image in SONAR.iter().flat_map(|n| chips(n)) {
        let lut: Vec<u8> = (0..256)
            .map(|i| image.get(0x10 + (i / 32) as u8, (i % 32) as u8).unwrap())
            .collect();
        assert_eq!(lut, wave.lut);
        let mut out = ConfigImage::default();
        wave.apply_lut(&mut out).unwrap();
        assert_eq!(out.get(0x13, 3), image.get(0x13, 3));
    }
    // PeriodicWave Cout is CAB bank A byte 5 of the wave CAB (CAB1 or CAB4).
    let f3 = chips("okika_sonar_fpaa3.ahf").remove(0);
    assert_eq!(f3.get(cab_bank_a(4).unwrap(), 5), Some(0x55));
    assert!((wave.value(13).unwrap() - 2.99).abs() < 0.03);
}

#[test]
fn io5_selectors_match_the_measured_outputs() {
    // 4osc_dig: IO5P carried Clock0 on every chip; FPAA0's IO5N carried
    // 245 kHz (Clock3 = 16 MHz / 64), the others' IO5N Clock0.
    let dig = chips("okika_4osc_dig.ahf");
    let sel: Vec<Io5Output> = dig.iter().map(|i| Io5Output::decode(i).unwrap()).collect();
    assert!(sel.iter().all(|s| s.p == DigitalSignal::Clock(0)));
    assert_eq!(sel[0].n, DigitalSignal::Clock(3));
    assert!(sel[1..].iter().all(|s| s.n == DigitalSignal::Clock(0)));
    assert_eq!(ChipClocks::decode(&dig[0]).clock_hz(16e6, 3), Some(250e3));
    // 4osc_comp: IO5P carried CAB1's comparator.
    let comp = chips("okika_4osc_comp.ahf");
    assert_eq!(
        Io5Output::decode(&comp[0]).unwrap().p,
        DigitalSignal::Comparator(1)
    );
    // Analogue IO5 (the sine designs) has no digital selection.
    assert!(Io5Output::decode(&chips("okika_4osc.ahf")[0]).is_none());
    // apply() keeps the unknown high nibbles.
    let mut img = dig[1].clone();
    Io5Output {
        p: DigitalSignal::Clock(0),
        n: DigitalSignal::Clock(3),
    }
    .apply(&mut img)
    .unwrap();
    assert_eq!(img.get(0x01, 13), dig[0].get(0x01, 13));
}

#[test]
fn oscillator_layout_agrees_with_the_cam_model() {
    for image in chips("okika_4osc.ahf") {
        let c = cab(&image, 1);
        assert_eq!(c.layout, CabLayout::OscillatorSine);
        assert!(SineOscillator::looks_like(c.caps()));
    }
}

#[test]
fn bilinear_probe_is_built_from_public_bytes_only() {
    use aarnn_an231::routing::bilinear_probe;
    let comp = chips("okika_4osc_comp.ahf").remove(0);
    let sonar3 = chips("okika_sonar_fpaa3.ahf").remove(0);
    let lp = BilinearFilter::synthesize(40e3, 1.0, 4e6).unwrap();
    let probe = bilinear_probe(&comp, lp, None).unwrap();
    // CAB1-3 are FPAA3's (capacitor 0 of CAB1 aside: unused, 0 either way);
    // CAB4 and banks 00-02 are 4osc_comp's.
    for cab in 1..=3u8 {
        let (mut a, mut b) = (
            CabImage::read(&probe, cab).unwrap(),
            CabImage::read(&sonar3, cab).unwrap(),
        );
        a.a[0] = a.a[0].filter(|v| *v != 0);
        b.a[0] = b.a[0].filter(|v| *v != 0);
        // bytes 4osc_comp wrote and the layout does not are reset to 0
        for i in 0..32 {
            if b.a[i].is_none() && a.a[i] == Some(0) {
                a.a[i] = None;
            }
            if b.b[i].is_none() && a.b[i] == Some(0) {
                a.b[i] = None;
            }
        }
        assert_eq!(a, b, "CAB{cab}");
    }
    assert_eq!(
        CabImage::read(&probe, 4).unwrap(),
        CabImage::read(&comp, 4).unwrap()
    );
    for bank in 0..=2u8 {
        for byte in 0..32u8 {
            assert_eq!(probe.get(bank, byte), comp.get(bank, byte));
        }
    }
    // Every byte the probe changes takes a value some public design has at
    // that bank and byte, or the reset value.
    let all = all_chips();
    for (bank, byte, _, new) in comp.changes(&probe) {
        let v = new.unwrap();
        assert!(
            v == 0 || all.iter().any(|(_, c)| c.get(bank, byte) == Some(v)),
            "bank {bank:02X} byte {byte} = {v:02X}"
        );
    }
    let value_changes = comp
        .changes(&probe)
        .iter()
        .filter(|(_, _, o, n)| o.unwrap_or(0) != n.unwrap_or(0))
        .count();
    assert_eq!(value_changes, 110, "the hardware run's byte-by-byte path");
    // A design without the oscillator in CAB4 is refused.
    assert!(bilinear_probe(&chips("okika_4osc.ahf")[0], lp, None).is_err());
}

#[test]
fn composer_rebuilds_public_designs_and_flags_new_placements() {
    use aarnn_an231::routing::{ChipComposition, CompositionNote, primary_stream};
    // Every public chip, recomposed from its base and its identified CABs.
    for (name, image) in all_chips() {
        let mut c = ChipComposition::from_base(&image).unwrap();
        for n in 1..=4u8 {
            let img = CabImage::read(&image, n).unwrap();
            if !img.is_empty() {
                c.place(n, CabConfig::identify(&img).unwrap()).unwrap();
            }
        }
        let notes = c.notes();
        assert!(
            notes
                .iter()
                .all(|n| !matches!(n, CompositionNote::UnseenPlacement { .. })),
            "{name}: {notes:?}"
        );
        assert_eq!(c.image().unwrap(), image, "{name}");
    }
    // Two oscillators on one chip: CAB1 (on IO5) and CAB4, both placements
    // public; four use CAB2/CAB3, which no public design did for this layout.
    let osc = chips("okika_4osc.ahf");
    let caps = |i: usize| cab(&osc[i], 1).caps();
    let mut two = ChipComposition::from_base(&osc[0]).unwrap();
    two.place(1, CabConfig::oscillator(caps(0))).unwrap();
    two.place(4, CabConfig::oscillator(caps(3))).unwrap();
    assert!(two.notes().is_empty(), "{:?}", two.notes());
    assert_eq!(
        two.resources()
            .iter()
            .flatten()
            .map(|r| r.opamps)
            .sum::<u8>(),
        4
    );
    let mut four = two.clone();
    four.place(2, CabConfig::oscillator(caps(1))).unwrap();
    four.place(3, CabConfig::oscillator(caps(2))).unwrap();
    assert_eq!(
        four.notes(),
        vec![
            CompositionNote::UnseenPlacement {
                cab: 2,
                layout: CabLayout::OscillatorSine
            },
            CompositionNote::UnseenPlacement {
                cab: 3,
                layout: CabLayout::OscillatorSine
            },
        ]
    );
    // A four-chip primary of compositions parses back to the same images.
    let images: Vec<ConfigImage> = vec![
        two.image().unwrap(),
        four.image().unwrap(),
        osc[2].clone(),
        osc[3].clone(),
    ];
    let stream = primary_stream(&images).unwrap();
    let parsed = ConfigStream::parse(&stream.to_bytes().unwrap()).unwrap();
    for (f, img) in parsed.frames.iter().zip(&images) {
        assert_eq!(&ConfigImage::from_frame(f).unwrap(), img);
    }
    // The LUT is one per chip; an input from an empty CAB is refused.
    let sonar1 = chips("okika_sonar_fpaa1.ahf").remove(0);
    let wave = cab(&sonar1, 1);
    let mut lut2 = ChipComposition::from_base(&sonar1).unwrap();
    lut2.place(1, wave.clone()).unwrap();
    lut2.place(4, wave).unwrap();
    assert!(lut2.notes().contains(&CompositionNote::LutShared));
    assert!(lut2.image().is_err());
    let mut dangling = ChipComposition::from_base(&sonar1).unwrap();
    dangling.place(3, cab(&sonar1, 3)).unwrap();
    assert!(
        dangling.image().is_err(),
        "CAB3's band pass reads an empty CAB2"
    );
}

#[test]
fn trisqr_integrator_law_fits_the_hardware_sweeps() {
    use aarnn_an231::routing::TriSqrOscillator;
    let base = cab(&chips("okika_4osc_sq.ahf")[0], 1).caps();
    let (mut duty_max, mut cint_errs) = (0.0f64, Vec::new());
    for byte in 4..=7usize {
        let csv = data(&format!("sweeps/trisqr_fpaa0_b03_byte{byte}.csv"));
        for line in csv.lines().skip(1) {
            let v: Vec<f64> = line.split(',').map(|x| x.parse().unwrap()).collect();
            let mut caps = base;
            caps[byte] = v[0] as u8;
            let osc = TriSqrOscillator { caps };
            duty_max = duty_max.max((osc.duty().unwrap() - v[2]).abs());
            if byte <= 5 {
                cint_errs.push((osc.predict_hz(4e6).unwrap() / v[1] - 1.0).abs());
            }
        }
    }
    assert!(duty_max < 0.005, "duty {duty_max}");
    let mean = cint_errs.iter().sum::<f64>() / cint_errs.len() as f64;
    let max = cint_errs.iter().cloned().fold(0.0, f64::max);
    assert!(mean < 0.005 && max < 0.015, "mean {mean} max {max}");
}

#[test]
fn hardware_runs_kept_the_neighbouring_circuits_running() {
    // Building an oscillator into CAB4 next to 4osc's CAB1 oscillator, one
    // byte at a time: CAB1 stayed at 80.18 kHz (readings that dip together on
    // every chip are measurement artefacts; take the median).
    let two = data("sweeps/two_osc_fpaa0.csv");
    let mut hz: Vec<f64> = two
        .lines()
        .skip(1)
        .map(|l| l.split(',').nth(5).unwrap().parse().unwrap())
        .collect();
    assert_eq!(hz.len(), 38);
    hz.sort_by(f64::total_cmp);
    assert!((hz[19] / 80_180.0 - 1.0).abs() < 0.001);
    // Building band passes into CAB2 and CAB3 next to 4osc_comp's comparator
    // (CAB1) and oscillator (CAB4): the comparator kept 80.1 kHz, duty 0.33.
    let chain = data("sweeps/probe_chain_fpaa0.csv");
    let rows: Vec<Vec<String>> = chain
        .lines()
        .skip(1)
        .map(|l| l.split(',').map(String::from).collect())
        .collect();
    assert_eq!(rows.len(), 114);
    for r in &rows[..70] {
        assert!(r[1] == "05" || r[1] == "06" || r[1] == "07" || r[1] == "08");
        let (f, h): (f64, f64) = (r[5].parse().unwrap(), r[6].parse().unwrap());
        assert!((f / 80_130.0 - 1.0).abs() < 0.02 && (h - 0.33).abs() < 0.02);
    }
    // The finished probe: no crossings (the negative result in routing.md).
    assert_eq!(rows[113][5], "0.0");
}
