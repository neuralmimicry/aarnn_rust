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
    DigitalSignal, InvertingGain, Io5Output, Io5Pin, PeriodicWave, Source,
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
    // Slot 0 (bank B byte 6) feeds the comparator: the second band pass
    // (CAB3) in both. Slot 1 (byte 29) feeds the filter: the LUT CAB
    // (CAB1 in FPAA1, CAB4 in FPAA3). Decoded on crowpi2 on 9 Dec 2026.
    assert_eq!(a.input_source(0, 4), Some(Source::Cab(3)));
    assert_eq!(b.input_source(0, 1), Some(Source::Cab(3)));
    assert_eq!(a.input_source(1, 4), Some(Source::Cab(1)));
    assert_eq!(b.input_source(1, 1), Some(Source::Cab(4)));
    // Re-pointing FPAA1's CAB4 config for CAB1 gives FPAA3's CAB1 bytes,
    // apart from capacitor 0, which the exporter wrote in one and not the
    // other (unused, reset value 0).
    let mut relocated = a.clone();
    relocated.set_input(0, 1, Source::Cab(3)).unwrap();
    relocated.set_input(1, 1, Source::Cab(4)).unwrap();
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
    // Oscillators in all four CABs: CAB1/CAB4 are public placements, CAB2/CAB3
    // were checked on crowpi2, so a four-oscillator chip has no notes.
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
    assert!(four.notes().is_empty(), "{:?}", four.notes());
    // A layout in a CAB neither a public design nor the hardware used.
    let mut odd = two.clone();
    odd.place(2, cab(&chips("okika_4osc_comp.ahf")[0], 1))
        .unwrap();
    assert!(odd.notes().contains(&CompositionNote::UnseenPlacement {
        cab: 2,
        layout: CabLayout::Comparator
    }));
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

fn csv_rows(name: &str) -> Vec<Vec<String>> {
    data(&format!("sweeps/{name}"))
        .lines()
        .skip(1)
        .map(|l| l.split(',').map(String::from).collect())
        .collect()
}

/// peak / threshold of a sine sliced by a comparator with this duty.
fn peak(duty: f64) -> f64 {
    1.0 / (std::f64::consts::PI * duty).cos()
}

#[test]
fn bilinear_filter_matches_the_hardware_ratios() {
    // Cint 46/92/255 against 185 at three oscillator frequencies.
    let rows = csv_rows("bilinear_cint_fpaa0.csv");
    let mut errs = Vec::new();
    for target in ["80000", "40000", "120000"] {
        let r: Vec<&Vec<String>> = rows.iter().filter(|x| x[0] == target).collect();
        let f = r.iter().map(|x| x[4].parse::<f64>().unwrap()).sum::<f64>() / r.len() as f64;
        let duty = |ci: &str| {
            let v: Vec<f64> = r
                .iter()
                .filter(|x| x[2] == ci)
                .map(|x| x[5].parse().unwrap())
                .collect();
            v.iter().sum::<f64>() / v.len() as f64
        };
        let base = BilinearFilter {
            cin: 12,
            cint: 185,
            cout: 12,
        };
        for ci in [46u8, 92, 255] {
            let model =
                BilinearFilter { cint: ci, ..base }.magnitude(f, 4e6) / base.magnitude(f, 4e6);
            let measured = peak(duty(&ci.to_string())) / peak(duty("185"));
            errs.push((measured / model - 1.0).abs());
            // one comparator clock of duty quantisation either way
            let q = f / 4e6;
            let lo = peak(duty(&ci.to_string()) - q) / peak(duty("185") + q);
            let hi = peak(duty(&ci.to_string()) + q) / peak(duty("185") - q);
            assert!(lo.min(hi) <= model && model <= lo.max(hi), "{target} {ci}");
        }
    }
    let mean = errs.iter().sum::<f64>() / errs.len() as f64;
    assert!(mean < 0.025, "mean {mean}");
    // Cin (gain) and Cout (gain and corner) at 40 kHz.
    let rows = csv_rows("bilinear_cin_cout_fpaa0.csv");
    let f = rows
        .iter()
        .map(|x| x[3].parse::<f64>().unwrap())
        .sum::<f64>()
        / rows.len() as f64;
    let duty = |b: &str, v: &str| {
        let d: Vec<f64> = rows
            .iter()
            .filter(|x| x[0] == b && x[1] == v)
            .map(|x| x[4].parse().unwrap())
            .collect();
        d.iter().sum::<f64>() / d.len() as f64
    };
    let base = BilinearFilter {
        cin: 12,
        cint: 185,
        cout: 12,
    };
    let mut worst = 0.0f64;
    for (byte, v) in [
        ("7", 10u8),
        ("7", 14),
        ("6", 8),
        ("6", 10),
        ("6", 14),
        ("6", 18),
    ] {
        let f2 = if byte == "7" {
            BilinearFilter { cin: v, ..base }
        } else {
            BilinearFilter { cout: v, ..base }
        };
        let model = f2.magnitude(f, 4e6) / base.magnitude(f, 4e6);
        let measured = peak(duty(byte, &v.to_string())) / peak(duty(byte, "12"));
        worst = worst.max((measured / model - 1.0).abs());
    }
    assert!(worst < 0.01, "worst {worst}");
}

#[test]
fn measure_paths_of_the_configurations_run_on_crowpi2() {
    use aarnn_an231::routing::{ChipComposition, MeasurePath};
    let comp = chips("okika_4osc_comp.ahf").remove(0);
    let sonar1 = chips("okika_sonar_fpaa1.ahf").remove(0);
    let sonar3 = chips("okika_sonar_fpaa3.ahf").remove(0);
    let osc = |i: usize| cab(&chips("okika_4osc.ahf")[i], 1);
    // F1: comparator in CAB1 reads an oscillator in CAB3 (IO5P = A1).
    let mut f1 = ChipComposition::from_base(&comp).unwrap();
    f1.place(1, cab(&sonar3, 1)).unwrap();
    f1.place(3, osc(0)).unwrap();
    f1.place(4, osc(1)).unwrap();
    assert_eq!(
        f1.measurable_oscillators(),
        vec![MeasurePath {
            oscillator_cab: 3,
            comparator_cab: 1,
            relay_cab: None,
            selector: 1
        }]
    );
    // F3: the same layout in CAB4 reads CAB3; IO5P switched to A4.
    let mut f3 = ChipComposition::from_base(&comp).unwrap();
    f3.place(4, cab(&sonar1, 4)).unwrap();
    f3.place(3, osc(0)).unwrap();
    f3.place(1, osc(1)).unwrap();
    f3.select_io5p(4).unwrap();
    assert_eq!(f3.measurable_oscillators()[0].selector, 4);
    assert_eq!(
        Io5Output::decode(&f3.image().unwrap()).unwrap().p,
        DigitalSignal::Comparator(4)
    );
    // G1: an oscillator in CAB2, relayed by CAB3's band pass.
    let mut g1 = ChipComposition::from_base(&comp).unwrap();
    g1.place(1, cab(&sonar3, 1)).unwrap();
    g1.place(2, osc(0)).unwrap();
    g1.place(3, cab(&sonar3, 3)).unwrap();
    g1.place(4, osc(1)).unwrap();
    assert_eq!(g1.measurable_oscillators()[0].relay_cab, Some(3));
    assert_eq!(g1.measurable_oscillators()[0].oscillator_cab, 2);
    // 4osc_comp itself: CAB1's comparator reads CAB4.
    let mut c = ChipComposition::from_base(&comp).unwrap();
    c.place(1, cab(&comp, 1)).unwrap();
    c.place(4, cab(&comp, 4)).unwrap();
    assert_eq!(c.measurable_oscillators()[0].oscillator_cab, 4);
    assert_eq!(
        c.routed_paths().iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        vec![Io5Pin::P]
    );
}

#[test]
fn phase_c_and_d_stayed_inside_the_safety_limits() {
    let rows = csv_rows("phase_cd_fpaa0.csv");
    assert!(rows.len() > 100);
    for r in &rows {
        assert_eq!(r[4], "0x0", "throttled at {}", r[0]);
        assert_eq!(r[5], "true", "pins at {}", r[0]);
        let rise: f64 = r[2].parse::<f64>().unwrap() - r[3].parse::<f64>().unwrap();
        assert!(rise <= 3.0, "temperature at {}", r[0]);
    }
}

/// One FilterBilinear magnitude comparison from the prescaled-clock run.
struct SlowPoint {
    clock_hz: f64,
    filter: BilinearFilter,
    measured: f64,
    model: f64,
    in_quantisation: bool,
}

/// The 7 Dec 2026 run (`bilinear_slow_fpaa0.csv`): the 5 Dec probe with the
/// whole chip on one prescaled CAB clock, so the oscillator, band passes and
/// comparator slow down with the filter, and the filter is compared at a
/// fixed fraction of its clock. Rows whose frequency is more than 1 % off
/// their clock's median are dropped (bursts the scheduler interrupted: three
/// at 51.3 kHz). Returns the comparisons, and per clock (oscillator /
/// clock, peak / threshold of the Cint 185 reference).
fn slow_points() -> (Vec<SlowPoint>, Vec<(f64, f64, f64)>) {
    use aarnn_an231::cam::{PIKA_ACLK_HZ, cab_clock_hz};
    let rows = csv_rows("bilinear_slow_fpaa0.csv");
    let mut clocks: Vec<f64> = Vec::new();
    for r in &rows {
        let clock: f64 = r[0].parse().unwrap();
        // The clock column is the decoded prescaler and Clock0 divider.
        let (sys, c0) = (r[1].parse::<u8>().unwrap(), r[2].parse::<u8>().unwrap());
        assert!((cab_clock_hz(PIKA_ACLK_HZ, sys, c0) / clock - 1.0).abs() < 1e-6);
        if !clocks.contains(&clock) {
            clocks.push(clock);
        }
    }
    let base_a = BilinearFilter {
        cin: 12,
        cint: 185,
        cout: 12,
    };
    let base_c = BilinearFilter {
        cint: 255,
        ..base_a
    };
    let mut points = Vec::new();
    let mut levels = Vec::new();
    for clock in clocks {
        let group: Vec<&Vec<String>> = rows
            .iter()
            .filter(|r| r[0].parse::<f64>().unwrap() == clock)
            .collect();
        let mut f: Vec<f64> = group.iter().map(|r| r[8].parse().unwrap()).collect();
        f.sort_by(f64::total_cmp);
        let f_med = f[f.len() / 2];
        let kept: Vec<&&Vec<String>> = group
            .iter()
            .filter(|r| (r[8].parse::<f64>().unwrap() / f_med - 1.0).abs() <= 0.01)
            .collect();
        let duty = |set: &str, fl: BilinearFilter| -> Option<f64> {
            let d: Vec<f64> = kept
                .iter()
                .filter(|r| {
                    r[3] == set
                        && r[4] == fl.cin.to_string()
                        && r[5] == fl.cint.to_string()
                        && r[6] == fl.cout.to_string()
                })
                .map(|r| r[9].parse().unwrap())
                .collect();
            (!d.is_empty()).then(|| d.iter().sum::<f64>() / d.len() as f64)
        };
        levels.push((clock, f_med / clock, peak(duty("A", base_a).unwrap())));
        // A: Cint 46/92/255 against 185; C: Cout 1/2/4/8 against 12 at Cint 255.
        let sets = [
            (
                "A",
                base_a,
                [46u8, 92, 255]
                    .map(|cint| BilinearFilter { cint, ..base_a })
                    .to_vec(),
            ),
            (
                "C",
                base_c,
                [1u8, 2, 4, 8]
                    .map(|cout| BilinearFilter { cout, ..base_c })
                    .to_vec(),
            ),
        ];
        for (set, base, variants) in sets {
            let Some(d0) = duty(set, base) else { continue };
            for v in variants {
                let Some(dv) = duty(set, v) else { continue };
                let model = v.magnitude(f_med, clock) / base.magnitude(f_med, clock);
                // one comparator clock of duty quantisation either way
                let q = f_med / clock;
                let lo = peak(dv - q) / peak(d0 + q);
                let hi = peak(dv + q) / peak(d0 - q);
                points.push(SlowPoint {
                    clock_hz: clock,
                    filter: v,
                    measured: peak(dv) / peak(d0),
                    model,
                    in_quantisation: lo.min(hi) <= model && model <= lo.max(hi),
                });
            }
        }
    }
    (points, levels)
}

#[test]
fn bilinear_filter_holds_at_synaptic_clocks() {
    let (points, levels) = slow_points();
    let err = |p: &SlowPoint| (p.measured / p.model - 1.0).abs();
    for p in &points {
        assert!(
            p.in_quantisation,
            "{} Hz, {:?}: {} vs {}",
            p.clock_hz, p.filter, p.measured, p.model
        );
    }
    // The prescaled clocks: 51.3 kHz, 10 kHz, 2.5 kHz, 1 kHz, 250 Hz.
    let slow: Vec<&SlowPoint> = points.iter().filter(|p| p.clock_hz < 1e6).collect();
    assert_eq!(slow.len(), 35);
    let mean = slow.iter().map(|p| err(p)).sum::<f64>() / slow.len() as f64;
    let max = slow.iter().map(|p| err(p)).fold(0.0, f64::max);
    assert!(mean < 0.004, "mean {mean}");
    assert!(max < 0.022, "max {max}");
    // Synaptic time constants (5-100 ms): 14 comparisons, all within 0.5 %.
    let tau_ms = |p: &SlowPoint| p.filter.tau_s(p.clock_hz) * 1e3;
    let synaptic: Vec<&&SlowPoint> = slow
        .iter()
        .filter(|p| (5.0..=100.0).contains(&tau_ms(p)))
        .collect();
    assert_eq!(synaptic.len(), 14);
    assert!(synaptic.iter().all(|p| err(p) < 0.005));
    // Beyond, towards homeostatic leaks: 102-1022 ms (Cout 1-8 at 250 Hz, 1-2
    // at 1 kHz, 1 at 2.5 kHz).
    let long: Vec<&&SlowPoint> = slow.iter().filter(|p| tau_ms(p) > 100.0).collect();
    assert_eq!(long.len(), 7);
    assert!(long.iter().all(|p| err(p) < 0.005));
    assert!(long.iter().any(|p| tau_ms(p) > 1000.0));
    // The oscillator (a switched-capacitor circuit on the same clock) ran at
    // the same fraction of every clock, so the prescaled clocks are what the
    // decoded divider codes say; and the chain's absolute level (the Cint
    // 185 reference's peak / threshold) stayed within 0.6 % from 4 MHz-equal
    // ratios down to 250 Hz, so no leak shows over clock periods up to 4 ms.
    let (_, r0, _) = levels[0];
    let (_, _, l0) = levels[1];
    for (clock, ratio, level) in &levels {
        assert!((ratio / r0 - 1.0).abs() < 0.0015, "{clock} Hz: {ratio}");
        if *clock < 1e6 {
            assert!((level / l0 - 1.0).abs() < 0.007, "{clock} Hz: {level}");
        }
    }
}

#[test]
fn slow_tau_run_stopped_at_its_temperature_limit() {
    // Every logged step of the 7 Dec run: pins high, no throttling. The SoC
    // warmed by up to 3.9 C under the measurement's busy-wait sampling and
    // the run stopped (and the board was restored) at the first reading
    // over the 4 C guard.
    let rows = csv_rows("slow_tau_steps_fpaa0.csv");
    assert!(rows.len() > 190);
    for (i, r) in rows.iter().enumerate() {
        assert_eq!(r[4], "0x0", "throttled at {}", r[0]);
        assert_eq!(r[5], "true", "pins at {}", r[0]);
        let rise: f64 = r[2].parse::<f64>().unwrap() - r[3].parse::<f64>().unwrap();
        assert!(
            rise <= 4.0 || i == rows.len() - 1,
            "temperature at {}",
            r[0]
        );
    }
}

#[test]
fn lut_filter_probe_is_built_from_public_bytes_only() {
    use aarnn_an231::routing::{COMPARATOR_INPUT_BYTE, IO5P_SELECT, lut_filter_probe};
    let comp = chips("okika_4osc_comp.ahf").remove(0);
    let sonar1 = chips("okika_sonar_fpaa1.ahf").remove(0);
    let probe = lut_filter_probe(&comp, &sonar1, 0x08).unwrap();
    // CAB1-4 and the LUT are FPAA1's, IO cells stay 4osc_comp's (none used).
    for bank in (0x03..=0x0Au8).chain(0x10..=0x17) {
        for byte in 0..32u8 {
            assert_eq!(
                probe.get(bank, byte).filter(|v| *v != 0),
                sonar1.get(bank, byte).filter(|v| *v != 0),
                "bank {bank:02X} byte {byte}"
            );
        }
    }
    for byte in 0..32u8 {
        assert_eq!(probe.get(0x02, byte), comp.get(0x02, byte));
    }
    // Every byte is a public design's value at that bank and byte, except the
    // IO5P selector (A4: comparator 4, checked on hardware on 5 Dec).
    let all = all_chips();
    for (bank, byte, _, new) in comp.changes(&probe) {
        let v = new.unwrap();
        if (bank, byte) == IO5P_SELECT {
            assert_eq!(v, 0xA4);
            continue;
        }
        assert!(
            v == 0 || all.iter().any(|(_, c)| c.get(bank, byte) == Some(v)),
            "bank {bank:02X} byte {byte} = {v:02X}"
        );
    }
    // The comparator input is the only other byte a probe changes.
    let p10 = lut_filter_probe(&comp, &sonar1, 0x10).unwrap();
    let diff = probe.changes(&p10);
    assert_eq!(diff.len(), 1);
    assert_eq!((diff[0].0, diff[0].1), (0x0A, COMPARATOR_INPUT_BYTE));
    // A base without a digital IO5 is refused.
    assert!(lut_filter_probe(&chips("okika_4osc.ahf")[0], &sonar1, 0x08).is_err());
}

#[test]
fn the_lut_reaches_the_filter_through_fpaa1s_own_input() {
    // 7 Dec 2026: a continuous LUT sine (five periods per 256 samples, 39.06
    // kHz on the 2 MHz LUT clock) through B6 = 08 at 4 MHz; one-value sweeps
    // of the filter capacitors, as on 5 Dec with the oscillator.
    let rows = csv_rows("lut_filter_sine_fpaa0.csv");
    let duty = |b: &str, v: &str| {
        let d: Vec<f64> = rows
            .iter()
            .filter(|x| x[0] == b && x[1] == v)
            .map(|x| x[4].parse().unwrap())
            .collect();
        d.iter().sum::<f64>() / d.len() as f64
    };
    let f = 2e6 * 5.0 / 256.0;
    let base = BilinearFilter {
        cin: 12,
        cint: 185,
        cout: 12,
    };
    let ratio = |byte: &str, v: u8| {
        let fl = match byte {
            "5" => BilinearFilter { cint: v, ..base },
            "7" => BilinearFilter { cin: v, ..base },
            _ => BilinearFilter { cout: v, ..base },
        };
        let base_code = if byte == "5" { "185" } else { "12" };
        (
            peak(duty(byte, &v.to_string())) / peak(duty(byte, base_code)),
            fl.magnitude(f, 4e6) / base.magnitude(f, 4e6),
        )
    };
    // The gain (Cin) follows the model within 1 %: the LUT passes through
    // the filter's input capacitor.
    for v in [10u8, 14, 18] {
        let (m, model) = ratio("7", v);
        assert!((m / model - 1.0).abs() < 0.01, "Cin {v}: {m} vs {model}");
    }
    // Cint and Cout move it the model's way, but by up to 7 % less or more.
    let mut errs = Vec::new();
    for (byte, codes) in [("5", &[46u8, 92, 255][..]), ("6", &[8u8, 10, 14, 18][..])] {
        for &v in codes {
            let (m, model) = ratio(byte, v);
            assert_eq!(m > 1.0, model > 1.0, "byte {byte} = {v}");
            errs.push((m / model - 1.0).abs());
        }
    }
    let max = errs.iter().cloned().fold(0.0, f64::max);
    assert!(max > 0.05 && max < 0.07, "{max}");
    // On prescaled clocks (51.3 kHz, 10 kHz) the same LUT path deviates more:
    // the Cint ratios fall short of the model by 10-17 %.
    let slow = csv_rows("lut_filter_sine_slow_fpaa0.csv");
    for clock in ["51282.051", "10000.000"] {
        let d = |set: &str, cint: &str, cout: &str| {
            let v: Vec<f64> = slow
                .iter()
                .filter(|r| r[0] == clock && r[3] == set && r[5] == cint && r[6] == cout)
                .map(|r| r[9].parse().unwrap())
                .collect();
            v.iter().sum::<f64>() / v.len() as f64
        };
        let r46 = peak(d("A", "46", "12")) / peak(d("A", "185", "12"));
        let model46 = BilinearFilter { cint: 46, ..base }.magnitude(0.0098, 1.0)
            / base.magnitude(0.0098, 1.0);
        assert!(r46 > 1.05 && r46 / model46 < 0.9, "{clock}: {r46}");
        let r1 = peak(d("C", "255", "1")) / peak(d("C", "255", "12"));
        assert!(r1 > 1.2 && r1 < 1.4, "{clock}: {r1}");
    }
}

#[test]
fn lut_patterns_reach_the_comparator() {
    // Every comparator trace of the 7 Dec run, summarised: the high fraction,
    // how strongly it is locked to the 256-sample LUT period, and bursts.
    let rows = csv_rows("lut_filter_probe_fpaa0.csv");
    let get = |name: &str| rows.iter().find(|r| r[0] == name).unwrap();
    let f = |r: &Vec<String>, i: usize| r[i].parse::<f64>().unwrap();
    // B6 = 08 (FPAA1's): at a low threshold the comparator follows the LUT
    // through the filter and both band passes: two periods, one, a step, and
    // nothing for a silent LUT.
    for lut in ["two", "one", "step"] {
        let r = get(&format!("b608w_{lut}"));
        assert!(f(r, 10) > 0.1 && f(r, 11) > 0.3, "{lut}");
    }
    assert!(f(get("b608w_none"), 10) < 0.01);
    assert!(f(get("b608w_two"), 12) > f(get("b608w_one"), 12) + 0.5);
    // At FPAA1's threshold (GainInv Cin 99) that path stays below it; of the
    // single-bit B6 values only 10 gives an output there.
    for b6 in ["0x00", "0x01", "0x02", "0x04", "0x20", "0x40", "0x80"] {
        assert_eq!(f(get(&format!("b6_{b6}")), 10), 0.0, "{b6}");
    }
    assert!(f(get("b6_0x10"), 11) > 0.4);
    // B6 = 10 brings the LUT to the comparator without the filter: a step is
    // a 63.5 us burst (half the LUT period) whatever the filter's capacitors,
    // tau 1-64 us, and whichever comparator input (B29) is selected.
    for r in rows.iter().filter(|r| r[3] == "10" && r[5] == "step") {
        let len = f(r, 13);
        assert!((62.0..=82.0).contains(&len), "{}: {len}", r[0]);
    }
    let lens: Vec<f64> = rows
        .iter()
        .filter(|r| r[3] == "10" && r[5] == "step" && r[4] == "1A")
        .map(|r| f(r, 13))
        .collect();
    assert!(lens.iter().all(|l| (63.0..=65.0).contains(l)));
    // B29 = 1B with B6 = 08: a DC-coupled node after the filter, locked to the
    // LUT, whose time above threshold grows with the filter's tau, the same
    // at 4 MHz and on a 10 kHz clock (tau 0.43-25.6 ms there).
    let order = ["cint46", "cint92", "cint185", "cint255", "c8", "c4", "c2"];
    let fast: Vec<f64> = order
        .iter()
        .map(|n| (f(get(&format!("be_{n}_r1")), 10) + f(get(&format!("be_{n}_r2")), 10)) / 2.0)
        .collect();
    let slow: Vec<f64> = order
        .iter()
        .map(|n| f(get(&format!("bf_{n}")), 10))
        .collect();
    for i in 1..order.len() {
        assert!(fast[i] > fast[i - 1] - 0.005, "{}", order[i]);
        assert!(slow[i] > slow[i - 1] - 0.005, "{}", order[i]);
    }
    for (a, b) in fast.iter().zip(&slow) {
        assert!((a - b).abs() < 0.015, "{a} vs {b}");
    }
    assert!(fast[6] - fast[0] > 0.2);
    assert_eq!(
        f(get("bf_c1"), 10),
        1.0,
        "tau 25.6 ms: the output never falls back"
    );
}

#[test]
fn spike_input_run_stayed_inside_the_safety_limits() {
    let rows = csv_rows("spike_input_steps_fpaa0.csv");
    assert!(rows.len() > 1000);
    for r in &rows {
        assert_eq!(r[4], "0x0", "throttled at {}", r[0]);
        assert_eq!(r[5], "true", "pins at {}", r[0]);
        let rise: f64 = r[2].parse::<f64>().unwrap() - r[3].parse::<f64>().unwrap();
        assert!(rise <= 4.0, "temperature at {}", r[0]);
    }
    // The sleeping spaced sampler read a 4.9 Hz oscillator as the spinning
    // one did, at under a third of a core, without warming the SoC.
    let s = csv_rows("spaced_sampler_check_fpaa0.csv");
    for r in s.iter().filter(|r| r[1] == "4.9") {
        assert_eq!(r[3], "4.913");
        let cpu: f64 = r[5].parse().unwrap();
        let warm: f64 = r[8].parse::<f64>().unwrap() - r[7].parse::<f64>().unwrap();
        if r[2] == "new" {
            assert!(cpu < 35.0 && warm <= 0.0, "{r:?}");
        } else {
            assert!(cpu > 90.0 && warm > 1.0, "{r:?}");
        }
    }
}
