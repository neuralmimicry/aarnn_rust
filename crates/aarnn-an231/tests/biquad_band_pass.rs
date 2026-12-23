// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! FPAASonar's FilterBiquad band pass measured on crowpi2 (9 Dec 2026,
//! `routing::biquad_probe`; docs/an231/routing.md, "Band-pass biquad"):
//! an oscillator in CAB2 drives the biquad in CAB3, comparator 1 reads the
//! band pass (IO5P) and comparator 4 the oscillator (IO5N). A comparator's
//! duty gives its input's peak over its threshold, 1 / cos(pi duty).

use aarnn_an231::routing::BandPassBiquad;

/// The design: FPAASonar's caps with Cp = C4 (gain 1): CB 140, C4 13, C3 9,
/// Cp 13, CA 296, C2 19 (f0 40.9 kHz, Q 0.69 at 4 MHz).
const DESIGN: [u8; 8] = [0x46, 0x46, 0x0D, 0x09, 0x0D, 0x94, 0x94, 0x13];

fn data(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn csv_rows(name: &str) -> Vec<Vec<String>> {
    data(&format!("sweeps/{name}"))
        .lines()
        .skip(1)
        .map(|l| l.split(',').map(String::from).collect())
        .collect()
}

fn peak(duty: f64) -> f64 {
    1.0 / (std::f64::consts::PI * duty).cos()
}

fn mean(v: impl Iterator<Item = f64>) -> f64 {
    let v: Vec<f64> = v.collect();
    assert!(!v.is_empty());
    v.iter().sum::<f64>() / v.len() as f64
}

fn with(byte: usize, value: u8) -> [u8; 8] {
    let mut c = DESIGN;
    c[byte] = value;
    c
}

/// The band pass's level at `f_hz` relative to the design's.
fn level(caps: [u8; 8], f_hz: f64, f_clk: f64) -> f64 {
    let base = BandPassBiquad::from_caps(&DESIGN).magnitude(f_hz, f_clk);
    BandPassBiquad::from_caps(&caps).magnitude(f_hz, f_clk) / base
}

/// One capacitor poke at the fixed 40 kHz input (4 MHz CAB clock).
struct Point {
    byte: usize,
    value: u8,
    /// Band-pass peak over the mean of that byte's healed reads.
    measured: f64,
    /// `magnitude` ratio, which is also the band pass's level relative to
    /// the design's.
    model: f64,
    /// `sampled_magnitude` ratio.
    sampled: f64,
    /// C2 / CA relative to the design's: the coupling into the second
    /// (low-pass) integrator.
    coupling: f64,
}

fn cap_points() -> Vec<Point> {
    let rows = csv_rows("biquad_bandpass_fpaa0.csv");
    let ratio = |c: [u8; 8]| {
        let bq = BandPassBiquad::from_caps(&c);
        f64::from(bq.c2) / f64::from(bq.ca)
    };
    let mut out = Vec::new();
    for byte in 0..8usize {
        let b = byte.to_string();
        let heal: Vec<&Vec<String>> = rows
            .iter()
            .filter(|r| r[1] == "cap_heal" && r[3] == b)
            .collect();
        if heal.is_empty() {
            continue;
        }
        let base = peak(mean(heal.iter().map(|r| r[7].parse().unwrap())));
        let mut values: Vec<u8> = rows
            .iter()
            .filter(|r| r[1] == "cap" && r[3] == b)
            .map(|r| r[4].parse().unwrap())
            .collect();
        values.sort();
        values.dedup();
        for value in values {
            let r: Vec<&Vec<String>> = rows
                .iter()
                .filter(|r| r[1] == "cap" && r[3] == b && r[4] == value.to_string())
                .collect();
            let f = mean(r.iter().map(|x| x[6].parse().unwrap()));
            let caps = with(byte, value);
            out.push(Point {
                byte,
                value,
                measured: peak(mean(r.iter().map(|x| x[7].parse().unwrap()))) / base,
                model: level(caps, f, 4e6),
                sampled: BandPassBiquad::from_caps(&caps).sampled_magnitude(f, 4e6)
                    / BandPassBiquad::from_caps(&DESIGN).sampled_magnitude(f, 4e6),
                coupling: ratio(caps) / ratio(DESIGN),
            });
        }
    }
    out
}

#[test]
fn band_pass_follows_its_capacitors_within_its_range() {
    let points = cap_points();
    // C3 13 values, C2 10, C4 5, Cp 6, CB 2, CA 2.
    assert_eq!(points.len(), 38);
    let (inside, outside): (Vec<&Point>, Vec<&Point>) = points
        .iter()
        .partition(|p| p.model <= 1.05 && p.coupling <= 1.05);
    // With the band pass at or below its design level and C2 / CA at or
    // below the design's, the ratios follow the model: C3 and C2 move f0
    // from 23 to 75 kHz past the 40 kHz input, C4 sets Q and gain, Cp the
    // gain, CB and CA f0 and Q.
    assert_eq!(inside.len(), 27);
    let errs: Vec<f64> = inside
        .iter()
        .map(|p| (p.measured / p.model - 1.0).abs())
        .collect();
    let mean_err = errs.iter().sum::<f64>() / errs.len() as f64;
    let max_err = errs.iter().cloned().fold(0.0, f64::max);
    assert!(mean_err < 0.01, "mean {mean_err}");
    assert!(max_err < 0.02, "max {max_err}");
    // The sampled-data loop with undelayed damping fits closer.
    let sampled: Vec<f64> = inside
        .iter()
        .map(|p| (p.measured / p.sampled - 1.0).abs())
        .collect();
    let sampled_mean = sampled.iter().sum::<f64>() / sampled.len() as f64;
    assert!(
        sampled_mean < 0.5 * mean_err,
        "{sampled_mean} vs {mean_err}"
    );
    assert!(sampled.iter().all(|e| *e < 0.01));
    // C3 alone spans |H| 0.51-1.0 (f/f0 0.54-1.7).
    let c3: Vec<&&Point> = inside.iter().filter(|p| p.byte == 3).collect();
    assert_eq!(c3.len(), 13);
    assert!(c3.iter().any(|p| p.model < 0.52) && c3.iter().any(|p| p.model > 0.99));
    // Cp alone is a pure gain: 6/8/10 against 13 within 0.5 %.
    for p in inside.iter().filter(|p| p.byte == 4) {
        assert!((p.measured / p.model - 1.0).abs() < 0.005, "Cp {}", p.value);
    }
    // Outside that range every point reads below the model: a band pass
    // above 1.2 times its design level compresses (Cp 16-24, C4 8-10), and
    // a larger C2 / CA (C2 24-60, CA1 74) reads 2-12 % low with the band
    // pass itself at or below its design level (cause open).
    assert_eq!(outside.len(), 11);
    assert!(outside.iter().all(|p| p.measured < p.model));
    let worst = outside
        .iter()
        .map(|p| p.measured / p.model - 1.0)
        .fold(0.0, f64::min);
    assert!(worst > -0.17, "{worst}");
    for p in &outside {
        if p.model > 1.05 {
            assert!(
                p.model > 1.2 && matches!(p.byte, 2 | 4),
                "{} {}",
                p.byte,
                p.value
            );
        } else {
            assert!(
                p.coupling > 1.2 && matches!(p.byte, 6 | 7),
                "{} {}",
                p.byte,
                p.value
            );
        }
    }
}

#[test]
fn the_second_op_amp_is_the_low_pass() {
    // Comparator 1 on the biquad's other op-amp (CAB1 B6 = 10) over
    // oscillator retunes, normalised by comparator 4 on the oscillator:
    // the low pass V_lp = C2 / (CA w T) V_bp, DC gain Cp / C3. At 100 kHz
    // its predicted peak (0.6 of the threshold) never crosses.
    let rows = csv_rows("biquad_bandpass_fpaa0.csv");
    let mut n = 0;
    for target in [16_000u32, 25_000, 40_000, 60_000, 100_000] {
        let r: Vec<&Vec<String>> = rows
            .iter()
            .filter(|r| r[1] == "osc_sweep_cmp1_10" && r[2] == target.to_string())
            .collect();
        assert_eq!(r.len(), 3);
        // the oscillator's frequency, from the reference pin
        let f = mean(r.iter().map(|x| x[8].parse().unwrap()));
        let d1 = mean(r.iter().map(|x| x[7].parse().unwrap()));
        let d4 = mean(r.iter().map(|x| x[9].parse().unwrap()));
        let bq = BandPassBiquad::from_caps(&DESIGN);
        let wt = 2.0 * std::f64::consts::PI * f / 4e6;
        let lp = bq.magnitude(f, 4e6) * f64::from(bq.c2) / f64::from(bq.ca) / wt;
        if lp * peak(d4) < 1.0 {
            assert_eq!(d1, 0.0, "{target}: below threshold");
            continue;
        }
        let measured = peak(d1) / peak(d4);
        assert!(
            (measured / lp - 1.0).abs() < 0.035,
            "{target}: {measured} vs {lp}"
        );
        n += 1;
    }
    assert_eq!(n, 4);
}

#[test]
fn band_pass_ratios_hold_on_theta_and_gamma_clocks() {
    // The whole chip prescaled (SYS1 250, Clock0 4 or 20): oscillator, band
    // pass and comparators slow together, so the same capacitor pokes must
    // give the same ratios as at 4 MHz. Sleep-based spaced sampler, duty
    // over whole periods.
    let rows = csv_rows("prescaled_spaced_fpaa0.csv");
    let duty = |label: &str| {
        mean(
            rows.iter()
                .filter(|r| r[1].starts_with(label))
                .map(|r| r[6].parse().unwrap()),
        )
    };
    let points = cap_points();
    let at4m = |byte: usize, v: u8| {
        points
            .iter()
            .find(|p| p.byte == byte && p.value == v)
            .unwrap()
            .measured
    };
    for (tag, clock, f) in [("bqs4k", 4e3, 40.15), ("bqs800", 800.0, 8.03)] {
        let hz = mean(
            rows.iter()
                .filter(|r| r[1].starts_with(tag))
                .map(|r| r[4].parse().unwrap()),
        );
        assert!((hz / f - 1.0).abs() < 0.005, "{tag}: {hz} Hz");
        let base = peak(duty(&format!("{tag}_base")));
        for (byte, v) in [(3usize, 5u8), (3, 16), (4, 8)] {
            let measured = peak(duty(&format!("{tag}_c{byte}_{v:#04x}_r"))) / base;
            let model = level(with(byte, v), hz, clock);
            assert!(
                (measured / model - 1.0).abs() < 0.02,
                "{tag} byte {byte} = {v}: {measured} vs {model}"
            );
            assert!(
                (measured / at4m(byte, v) - 1.0).abs() < 0.02,
                "{tag} {byte}"
            );
        }
        // f0 scales with the clock: 40.9 kHz at 4 MHz is 40.9 / 8.18 Hz.
        let f0 = BandPassBiquad::from_caps(&DESIGN).center_hz(clock);
        assert!((f0 / (40_901.0 * clock / 4e6) - 1.0).abs() < 0.001);
    }
}

#[test]
fn magnitude_is_the_band_pass_prototype() {
    let bq = BandPassBiquad::from_caps(&DESIGN);
    let f0 = bq.center_hz(4e6);
    assert!((f0 - 40_901.0).abs() < 5.0, "{f0}");
    assert!((bq.q() - 0.6918).abs() < 1e-3);
    assert!((bq.magnitude(f0, 4e6) - bq.gain()).abs() < 1e-12);
    // geometric symmetry about f0 and the -3 dB points at f0 / Q apart
    for k in [1.3, 2.0, 3.0] {
        let (lo, hi) = (bq.magnitude(f0 / k, 4e6), bq.magnitude(f0 * k, 4e6));
        assert!((lo - hi).abs() < 1e-12);
    }
    let bw = f0 / bq.q();
    let fl = (bw * bw / 4.0 + f0 * f0).sqrt() - bw / 2.0;
    assert!((bq.magnitude(fl, 4e6) - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-9);
    // The sampled-data form: exactly Cp / C4 at the prototype's centre,
    // and the prototype's shape within a few per cent up to 3 % of the
    // clock.
    assert!((bq.sampled_magnitude(f0, 4e6) - bq.gain()).abs() < 1e-9);
    for f in [16e3, 40e3, 80e3, 120e3] {
        let r = bq.sampled_magnitude(f, 4e6) / bq.magnitude(f, 4e6);
        assert!((r - 1.0).abs() < 0.05, "{f}: {r}");
    }
}
