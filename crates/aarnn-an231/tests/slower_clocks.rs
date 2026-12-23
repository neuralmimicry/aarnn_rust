// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The 9 Dec 2026 slower-clock run on crowpi2 (docs/an231/routing.md,
//! "Slower CAB clocks"): the 5 Dec FilterBilinear probe on prescaled CAB
//! clocks of 250 Hz, 125 Hz and 62.7 Hz (tau up to 4.07 s), read with the
//! sleeping spaced sampler, which was first checked against the spinning one.
//! Window 1 was aborted during setup (CAB4's oscillator was not retuned) and
//! its readings are left out; windows 2 and 3 are the measurement.

use aarnn_an231::cam::{PIKA_ACLK_HZ, cab_clock_hz};
use aarnn_an231::routing::BilinearFilter;

fn csv(name: &str) -> Vec<Vec<String>> {
    let path = format!("{}/tests/data/sweeps/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{path}: {e}"))
        .lines()
        .skip(1)
        .map(|l| l.split(',').map(String::from).collect())
        .collect()
}

fn num(s: &str) -> f64 {
    s.parse().unwrap_or_else(|_| panic!("not a number: {s:?}"))
}

/// peak / threshold of a sine sliced by a comparator with this duty.
fn peak(duty: f64) -> f64 {
    1.0 / (std::f64::consts::PI * duty).cos()
}

const BASE_A: BilinearFilter = BilinearFilter {
    cin: 12,
    cint: 185,
    cout: 12,
};
const BASE_C: BilinearFilter = BilinearFilter {
    cin: 12,
    cint: 255,
    cout: 12,
};

/// Prescaled comparisons: window 2 has 7 at 250 Hz and 7 at 125 Hz, window
/// 3 has 3 at 250 Hz (set A, the anchor) and 7 at 62.7 Hz.
const SLOW_COMPARISONS: usize = 24;

/// One reading of `bilinear_slower_fpaa0.csv`.
struct Reading {
    clock_hz: f64,
    set: String,
    filter: Option<BilinearFilter>,
    freq_hz: f64,
    duty: Option<f64>,
    window: u8,
    temp_c: f64,
}

fn readings() -> Vec<Reading> {
    csv("bilinear_slower_fpaa0.csv")
        .iter()
        .map(|r| {
            let clock_hz = num(&r[0]);
            // The clock column is the decoded prescaler and Clock0 divider.
            let (sys, c0) = (r[1].parse::<u8>().unwrap(), r[2].parse::<u8>().unwrap());
            assert!((cab_clock_hz(PIKA_ACLK_HZ, sys, c0) / clock_hz - 1.0).abs() < 1e-6);
            let filter = (r[3] != "clock").then(|| BilinearFilter {
                cin: r[4].parse().unwrap(),
                cint: r[5].parse().unwrap(),
                cout: r[6].parse().unwrap(),
            });
            Reading {
                clock_hz,
                set: r[3].clone(),
                filter,
                freq_hz: num(&r[8]),
                duty: r[9].parse().ok(),
                window: r[12].parse().unwrap(),
                temp_c: num(&r[14]),
            }
        })
        .collect()
}

/// (window, clock, oscillator / clock, reference level).
type Level = (u8, f64, f64, f64);

struct Point {
    window: u8,
    clock_hz: f64,
    filter: BilinearFilter,
    measured: f64,
    model: f64,
    in_quantisation: bool,
}

/// Per (window, clock): the comparisons against `BilinearFilter::magnitude`
/// (A: Cint 46/92/255 against 185; C: Cout 1/2/4/8 against 12 at Cint 255),
/// and (window, clock, oscillator / clock, reference level). Window 1 is
/// left out: it was aborted during setup with CAB4's oscillator untuned.
/// Readings whose frequency is more than 1 % off their clock's median are
/// dropped, as on 7 Dec.
fn points() -> (Vec<Point>, Vec<Level>) {
    let all = readings();
    let mut keys: Vec<(u8, f64)> = Vec::new();
    for r in all.iter().filter(|r| r.window != 1) {
        if !keys.contains(&(r.window, r.clock_hz)) {
            keys.push((r.window, r.clock_hz));
        }
    }
    let mut points = Vec::new();
    let mut levels = Vec::new();
    for (window, clock) in keys {
        let group: Vec<&Reading> = all
            .iter()
            .filter(|r| r.window == window && r.clock_hz == clock)
            .collect();
        let mut f: Vec<f64> = group.iter().map(|r| r.freq_hz).collect();
        f.sort_by(f64::total_cmp);
        let f_med = f[f.len() / 2];
        let kept: Vec<&&Reading> = group
            .iter()
            .filter(|r| (r.freq_hz / f_med - 1.0).abs() <= 0.01 && r.duty.is_some())
            .collect();
        let duty = |set: &str, fl: BilinearFilter| -> Option<f64> {
            let d: Vec<f64> = kept
                .iter()
                .filter(|r| r.set == set && r.filter == Some(fl))
                .map(|r| r.duty.unwrap())
                .collect();
            (!d.is_empty()).then(|| d.iter().sum::<f64>() / d.len() as f64)
        };
        let Some(level) = duty("A", BASE_A).map(peak) else {
            continue;
        };
        levels.push((window, clock, f_med / clock, level));
        let sets = [
            (
                "A",
                BASE_A,
                [46u8, 92, 255]
                    .map(|cint| BilinearFilter { cint, ..BASE_A })
                    .to_vec(),
            ),
            (
                "C",
                BASE_C,
                [1u8, 2, 4, 8]
                    .map(|cout| BilinearFilter { cout, ..BASE_C })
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
                points.push(Point {
                    window,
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
fn bilinear_filter_holds_on_slower_clocks() {
    let (points, levels) = points();
    let err = |p: &Point| (p.measured / p.model - 1.0).abs();
    for p in &points {
        assert!(
            p.in_quantisation,
            "window {} {} Hz, {:?}: {} vs {}",
            p.window, p.clock_hz, p.filter, p.measured, p.model
        );
    }
    let slow: Vec<&Point> = points.iter().filter(|p| p.clock_hz < 1e6).collect();
    assert_eq!(slow.len(), SLOW_COMPARISONS);
    let mean = slow.iter().map(|p| err(p)).sum::<f64>() / slow.len() as f64;
    let max = slow.iter().map(|p| err(p)).fold(0.0, f64::max);
    assert!(mean < 0.003, "mean {mean}");
    assert!(max < 0.006, "max {max}");
    // Below the 7 Dec floor: 14 comparisons at 125 Hz and 62.7 Hz, tau up to
    // 2.04 s and 4.07 s (Cint 255, Cout 1), all within 0.6 %.
    let below: Vec<&&Point> = slow.iter().filter(|p| p.clock_hz < 200.0).collect();
    assert_eq!(below.len(), 14);
    assert!(below.iter().all(|p| err(p) < 0.006));
    let tau_max = below
        .iter()
        .map(|p| p.filter.tau_s(p.clock_hz))
        .fold(0.0, f64::max);
    assert!(tau_max > 4.0, "{tau_max}");
    // The 250 Hz anchor of window 3 repeats window 2's 250 Hz level, so the
    // two windows' setups are the same operating point.
    let level = |w: u8, clock: f64| -> f64 {
        levels
            .iter()
            .find(|l| l.0 == w && (l.1 - clock).abs() < 1e-3)
            .unwrap()
            .3
    };
    assert!((level(3, 250.0) / level(2, 250.0) - 1.0).abs() < 0.001);
    // The oscillator (on the same clock) stayed within 0.4 % of its 4 MHz
    // fraction of the clock, so the codes give the decoded clocks (Clock0
    // codes 128 and 255 were new). It ran slightly slower on the slowest
    // clocks (the 62.7 Hz frequency is printed to 0.16 %).
    for window in [2u8, 3] {
        let w: Vec<&Level> = levels.iter().filter(|l| l.0 == window).collect();
        let r0 = w.iter().find(|l| l.1 == 4e6).unwrap().2;
        for (_, clock, ratio, _) in &w {
            assert!((ratio / r0 - 1.0).abs() < 0.004, "{clock} Hz: {ratio}");
        }
    }
}

/// The chain's level (the Cint 185 reference's peak / threshold) against
/// its window's 250 Hz level: unchanged within the noise at 125 Hz, 0.68 %
/// lower at 62.7 Hz. Read as a leak across the filter's integrator, an extra
/// Cout-equivalent capacitor G / f_clk, both clocks give G near 9-13 units
/// x Hz: about 0.2 units of Cout at 62.7 Hz. Timing CAB4's filter the same
/// evening ruled that reading out (G = 2 +- 2, `tests/leak_timing.rs`), so
/// the fall has another cause: the 62.7 Hz readout's clock quantisation, the
/// band passes or CAB1's filter (open).
#[test]
fn slower_clock_level_falls_slightly_at_62_hz() {
    let (_, levels) = points();
    let level = |w: u8, clock: f64| -> f64 {
        levels
            .iter()
            .find(|l| l.0 == w && (l.1 - clock).abs() < 1e-3)
            .unwrap()
            .3
    };
    let fall_125 = level(2, 125.0) / level(2, 250.0) - 1.0;
    let fall_62 = level(3, 16.0e6 / (500.0 * 510.0)) / level(3, 250.0) - 1.0;
    assert!(fall_125.abs() < 0.003, "125 Hz: {fall_125}");
    assert!((-0.009..-0.005).contains(&fall_62), "62.7 Hz: {fall_62}");
    // Level change per unit of extra Cout at this operating point (the
    // oscillator at 0.01 of the clock), from the model.
    let f = 0.01003;
    let per_unit =
        BilinearFilter { cout: 13, ..BASE_A }.magnitude(f, 1.0) / BASE_A.magnitude(f, 1.0) - 1.0;
    assert!((-0.045..-0.035).contains(&per_unit), "{per_unit}");
    // Extra units at f_clk relative to 250 Hz: G (1 / f_clk - 1 / 250).
    let g = |fall: f64, clock: f64| fall / per_unit / (1.0 / clock - 1.0 / 250.0);
    let (g_125, g_62) = (g(fall_125, 125.0), g(fall_62, 16.0e6 / (500.0 * 510.0)));
    assert!((5.0..20.0).contains(&g_62), "{g_62}");
    assert!((0.0..25.0).contains(&g_125), "{g_125}");
    assert!((g_125 / g_62 - 1.0).abs() < 0.5, "{g_125} vs {g_62}");
}

#[test]
fn sleeping_sampler_reads_as_the_spinning_one() {
    // Pairs of spaced bursts with the same read times, sleeping then
    // spinning: at 1 kHz (625 us apart, 25 periods of the 10 Hz
    // oscillator) and at 250 Hz (`--expected-hz 2.51`, 997 us apart).
    let rows: Vec<Vec<String>> = csv("spaced_sampler_ab_fpaa0.csv")
        .into_iter()
        .filter(|r| r[12] != "1")
        .collect();
    assert_eq!(rows.len(), 26);
    let mut keys: Vec<(String, String)> = Vec::new();
    for r in &rows {
        let k = (r[0].clone(), r[3].clone());
        if !keys.contains(&k) {
            keys.push(k);
        }
    }
    let mut warm = (0.0, 0.0, 0usize, 0usize);
    for (clock, cint) in keys {
        let mean = |mode: &str, col: usize| -> f64 {
            let v: Vec<f64> = rows
                .iter()
                .filter(|r| r[0] == clock && r[3] == cint && r[4] == mode)
                .map(|r| num(&r[col]))
                .collect();
            assert!(!v.is_empty(), "{clock} Hz Cint {cint} {mode}");
            v.iter().sum::<f64>() / v.len() as f64
        };
        let (d_sleep, d_spin) = (mean("sleeping", 9), mean("spinning", 9));
        let (f_sleep, f_spin) = (mean("sleeping", 8), mean("spinning", 8));
        assert!(
            (d_sleep - d_spin).abs() < 0.001,
            "{clock} Hz Cint {cint}: duty {d_sleep} vs {d_spin}"
        );
        assert!(
            (f_sleep / f_spin - 1.0).abs() < 0.001,
            "{clock} Hz Cint {cint}"
        );
    }
    for r in &rows {
        // Both kept the read schedule: the burst took words x interval.
        let expected_ms = num(&r[6]) * num(&r[5]) / 1e3;
        assert!((num(&r[7]) / expected_ms - 1.0).abs() < 0.001, "{r:?}");
        let rise = num(&r[15]) - num(&r[14]);
        if r[4] == "spinning" {
            warm.1 += rise;
            warm.3 += 1;
        } else {
            warm.0 += rise;
            warm.2 += 1;
        }
    }
    // A spinning burst warmed the SoC; a sleeping one did not, on average.
    let (sleep_rise, spin_rise) = (warm.0 / warm.2 as f64, warm.1 / warm.3 as f64);
    assert!(spin_rise > sleep_rise + 0.5, "{sleep_rise} {spin_rise}");
}

#[test]
fn slower_clock_windows_stayed_inside_their_guards() {
    // Every logged step: status pins high, no throttling, the SoC below
    // its window's guard (baseline + 6 C, or 65 C if lower).
    let steps = csv("slower_clock_steps_fpaa0.csv");
    assert!(steps.len() > 260);
    for r in &steps {
        assert_eq!(r[5], "0x0", "throttled at {}", r[0]);
        assert_eq!(r[6], "true", "pins at {}", r[0]);
        let (t, base) = (num(&r[3]), num(&r[4]));
        assert!(t <= (base + 6.0).min(65.0), "temperature at {}", r[0]);
    }
    // The 10 s temperature trace of the watcher, between the steps.
    let temps = csv("slower_clock_temps_fpaa0.csv");
    for window in ["2", "3"] {
        let base = num(&steps.iter().find(|r| r[1] == window).unwrap()[4]);
        let t: Vec<f64> = temps
            .iter()
            .filter(|r| r[1] == window)
            .map(|r| num(&r[2]))
            .collect();
        assert!(t.len() > 150, "window {window}");
        let max = t.iter().cloned().fold(0.0, f64::max);
        // Window 2 includes the spinning bursts of the sampler check; window
        // 3 ran sleeping bursts only (33 of 25 s at 62.7 Hz).
        let rise = if window == "2" { 5.0 } else { 3.0 };
        assert!(max <= base + rise, "window {window}: {max} vs {base}");
    }
    // Every reading logged its temperature.
    for r in readings().iter().filter(|r| r.window != 1) {
        assert!(r.temp_c > 40.0 && r.temp_c < 65.0);
    }
}
