// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The slow-clock leak timed on crowpi2 (9 Dec 2026, docs/an231/routing.md,
//! "The slow-clock leak, timed"). FPAA1's FilterBilinear in CAB4 reads an
//! oscillator; comparator 4 (IO5N) reads the oscillator, Okika's comparator
//! in CAB1 (IO5P) the filter's output. Both pins were traced by the sleeping
//! spaced sampler (`pika measure --trace`, 400 reads a period, intervals
//! debounced over 3 reads) at CAB clocks of 1 kHz down to 62.7 Hz, for four
//! filter settings (bank 09 bytes 7/5/6 = Cin/Cint/Cout):
//!
//! - C 12/185/12, the design (the control: a leak hardly moves it),
//! - A 1/16/1 and M 2/32/2, the same shape with Cout 1 and 2 (a leak of x
//!   units of Cout moves their lag by about 25 x / Cout degrees here),
//! - B 12/255/1, the slow setting itself (tau 4.07 s on 62.7 Hz; its lag at
//!   this input frequency hardly depends on a leak).
//!
//! Each setting was read at two comparator thresholds (C1 = 20 and A0), two
//! bursts each. A high interval's midpoint is the waveform's crest at any
//! threshold, so the delay from IO5N's crest to IO5P's is the filter's lag
//! plus a fixed lag of the path; at one clock the path is the same for every
//! setting, so lag(A) - lag(C) is the filter alone. The half-widths at two
//! thresholds give the amplitude (L = offset + A cos h).
//!
//! Window 4 used `muxP` (the oscillator in CAB3): it stopped on 62.7 and
//! 125 Hz, so window 5 used `leakQ40` (`examples/leak_probe.rs`, the same
//! codes in CAB2), which ran on every clock. Window 5 read 62.7 Hz twice; the
//! second pass reused the first pass's trace names, so only the second
//! pass's bursts are here.

use std::collections::BTreeMap;
use std::f64::consts::PI;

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

fn setting(cfg: &str) -> BilinearFilter {
    let (cin, cint, cout) = match cfg {
        "C" => (12, 185, 12),
        "A" => (1, 16, 1),
        "M" => (2, 32, 2),
        "B" => (12, 255, 1),
        _ => panic!("setting {cfg}"),
    };
    BilinearFilter { cin, cint, cout }
}

/// One traced burst of `leak_bursts_fpaa0.csv` with its high intervals.
struct Burst {
    window: u8,
    label: String,
    design: String,
    clock_hz: f64,
    cfg: String,
    c1: u8,
    temp_c: f64,
    /// Seconds per read.
    dt: f64,
    /// High intervals (rise, fall) in reads: IO5P (the filter's output)
    /// and IO5N (its input).
    p: Vec<(f64, f64)>,
    n: Vec<(f64, f64)>,
}

fn mid((rise, fall): (f64, f64)) -> f64 {
    0.5 * (rise + fall)
}

impl Burst {
    /// IO5N's period in reads (None when the input did not oscillate).
    fn period(&self) -> Option<f64> {
        if self.n.len() < 3 {
            return None;
        }
        let (first, last) = (mid(self.n[0]), mid(*self.n.last().unwrap()));
        Some((last - first) / (self.n.len() - 1) as f64)
    }

    fn freq(&self) -> f64 {
        1.0 / (self.period().unwrap() * self.dt)
    }

    /// Lag (degrees) of IO5P's crests behind the IO5N crest before each:
    /// the circular mean and its resultant length (1 = every period agrees).
    fn lag(&self) -> (f64, f64) {
        let per = self.period().unwrap();
        let (mut s, mut c, mut k) = (0.0, 0.0, 0.0);
        for &p in &self.p {
            let m = mid(p);
            let Some(n) = self.n.iter().map(|&n| mid(n)).rfind(|&n| n <= m) else {
                continue;
            };
            let a = 2.0 * PI * (m - n) / per;
            s += a.sin();
            c += a.cos();
            k += 1.0;
        }
        assert!(k >= 8.0, "{}: {k} periods", self.label);
        (
            s.atan2(c).to_degrees().rem_euclid(360.0),
            (s * s + c * c).sqrt() / k,
        )
    }

    /// Mean half-width of IO5P's high intervals, radians.
    fn half_width(&self) -> f64 {
        let per = self.period().unwrap();
        self.p.iter().map(|&(r, f)| PI * (f - r) / per).sum::<f64>() / self.p.len() as f64
    }
}

/// (rise, fall) intervals per pin: IO5P, IO5N.
type Edges = (Vec<(f64, f64)>, Vec<(f64, f64)>);

fn bursts() -> Vec<Burst> {
    let mut edges: BTreeMap<String, Edges> = BTreeMap::new();
    for r in csv("leak_edges_fpaa0.csv") {
        let e = edges.entry(r[0].clone()).or_default();
        let iv = (num(&r[2]), num(&r[3]));
        match r[1].as_str() {
            "16" => e.0.push(iv),
            "17" => e.1.push(iv),
            pin => panic!("pin {pin}"),
        }
    }
    csv("leak_bursts_fpaa0.csv")
        .into_iter()
        .map(|r| {
            let (p, n) = edges.remove(&r[1]).unwrap_or_default();
            Burst {
                window: r[0].parse().unwrap(),
                label: r[1].clone(),
                design: r[2].clone(),
                clock_hz: num(&r[3]),
                cfg: r[6].clone(),
                c1: u8::from_str_radix(&r[10], 16).unwrap(),
                temp_c: 0.5 * (num(&r[13]) + num(&r[14])),
                dt: num(&r[15]) / num(&r[16]),
                p,
                n,
            }
        })
        .collect()
}

fn mean(v: &[f64]) -> f64 {
    assert!(!v.is_empty());
    v.iter().sum::<f64>() / v.len() as f64
}

/// The CAB clocks of the prescaled chip (SYS1 250): Clock0 16, 64, 128, 255.
const CLOCKS: [f64; 4] = [1000.0, 250.0, 125.0, 16e6 / (500.0 * 510.0)];

/// Lag and amplitude per (window, clock, setting, threshold), each the mean
/// of its bursts: (lag deg, half-width rad, input frequency Hz, bursts).
type Groups = BTreeMap<(u8, u64, String, u8), (f64, f64, f64, usize)>;

fn groups(bursts: &[Burst]) -> Groups {
    let mut acc: BTreeMap<(u8, u64, String, u8), Vec<&Burst>> = BTreeMap::new();
    // Window 4's input (CAB3) ran on the model only on 1 kHz.
    let usable = |b: &&Burst| {
        !b.label.starts_with("scan") && (b.window == 5 || (b.clock_hz - 1000.0).abs() < 0.5)
    };
    for b in bursts.iter().filter(usable) {
        if b.period().is_none() || b.p.len() < 3 {
            continue;
        }
        acc.entry((b.window, b.clock_hz.round() as u64, b.cfg.clone(), b.c1))
            .or_default()
            .push(b);
    }
    acc.into_iter()
        .map(|(k, v)| {
            let lag = mean(&v.iter().map(|b| b.lag().0).collect::<Vec<_>>());
            let h = mean(&v.iter().map(|b| b.half_width()).collect::<Vec<_>>());
            let f = mean(&v.iter().map(|b| b.freq()).collect::<Vec<_>>());
            (k, (lag, h, f, v.len()))
        })
        .collect()
}

/// lag(setting) - lag(C) at one clock and threshold (degrees), with the
/// model's value for a leak of `leak` units of Cout in both.
fn model_diff(cfg: &str, f_in: f64, f_clk: f64, leak: f64) -> f64 {
    let lag = |f: BilinearFilter| -f.phase_leaky(f_in, f_clk, leak).to_degrees();
    lag(setting(cfg)) - lag(setting("C"))
}

/// One comparison of a setting with C: (window, clock Hz, setting,
/// threshold, measured lag(setting) - lag(C), model at no leak, degrees per
/// unit of leak).
type Diff = (u8, f64, String, u8, f64, f64, f64);

fn diffs(g: &Groups) -> Vec<Diff> {
    let mut out = Vec::new();
    for ((w, clk, cfg, c1), (lag, _, _, _)) in g {
        if cfg == "C" {
            continue;
        }
        let (c_lag, _, f_in, _) = g[&(*w, *clk, "C".to_string(), *c1)];
        let f_clk = CLOCKS
            .iter()
            .copied()
            .find(|f| f.round() as u64 == *clk)
            .unwrap();
        let d0 = model_diff(cfg, f_in, f_clk, 0.0);
        let sens = (model_diff(cfg, f_in, f_clk, 1e-3) - d0) / 1e-3;
        out.push((*w, f_clk, cfg.clone(), *c1, lag - c_lag, d0, sens));
    }
    out
}

/// Amplitude and offset (C1 units) of the output from its thresholds:
/// least squares L = offset + A cos h.
fn amplitude(g: &Groups, w: u8, clk: u64, cfg: &str) -> (f64, f64) {
    let pts: Vec<(f64, f64)> = g
        .iter()
        .filter(|((gw, gc, gs, _), _)| *gw == w && *gc == clk && gs == cfg)
        .map(|((_, _, _, c1), (_, h, _, _))| (h.cos(), f64::from(*c1)))
        .collect();
    assert!(pts.len() >= 2, "{w} {clk} {cfg}");
    let n = pts.len() as f64;
    let mx = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let my = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let a = pts.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>()
        / pts.iter().map(|p| (p.0 - mx).powi(2)).sum::<f64>();
    (a, my - a * mx)
}

/// Least squares for a few unknowns (normal equations, Gauss-Jordan):
/// returns the solution and the residuals' rms.
fn lstsq(rows: &[(Vec<f64>, f64)]) -> (Vec<f64>, f64) {
    let k = rows[0].0.len();
    let mut m = vec![vec![0.0; k + 1]; k];
    for (x, y) in rows {
        for i in 0..k {
            for j in 0..k {
                m[i][j] += x[i] * x[j];
            }
            m[i][k] += x[i] * y;
        }
    }
    for c in 0..k {
        let piv = (c..k)
            .max_by(|&a, &b| m[a][c].abs().total_cmp(&m[b][c].abs()))
            .unwrap();
        m.swap(c, piv);
        let pivot = m[c].clone();
        for (r, row) in m.iter_mut().enumerate() {
            if r != c {
                let f = row[c] / pivot[c];
                for (v, p) in row.iter_mut().zip(&pivot).skip(c) {
                    *v -= f * p;
                }
            }
        }
    }
    let beta: Vec<f64> = (0..k).map(|i| m[i][k] / m[i][i]).collect();
    let ss: f64 = rows
        .iter()
        .map(|(x, y)| (y - x.iter().zip(&beta).map(|(a, b)| a * b).sum::<f64>()).powi(2))
        .sum();
    (beta, (ss / (rows.len() - k) as f64).sqrt())
}

#[test]
fn cab3_oscillator_stops_on_slow_clocks_and_cab2_runs() {
    let bursts = bursts();
    let ratio = |b: &Burst| b.freq() / b.clock_hz;
    // Window 4, muxP: the synthesised 40 kHz codes in CAB3 (0.01004 of the
    // clock at 4 MHz) ran 6 % slow on 1 kHz ...
    let w4: Vec<&Burst> = bursts.iter().filter(|b| b.window == 4).collect();
    assert!(w4.iter().all(|b| b.design == "muxP"));
    let at = |clk: f64| -> Vec<&Burst> {
        w4.iter()
            .copied()
            .filter(|b| (b.clock_hz - clk).abs() < 0.5)
            .collect()
    };
    assert_eq!(at(1000.0).len(), 16);
    for b in at(1000.0) {
        assert!(ratio(b) > 0.0094 && ratio(b) < 0.0095, "{}", b.label);
    }
    // ... stopped on 62.7 and 125 Hz: IO5N (the oscillator through comparator
    // 4) held high and IO5P held low for every burst ...
    for clk in [CLOCKS[3], 125.0] {
        let v = at(clk);
        assert_eq!(v.len(), 16);
        assert!(v.iter().all(|b| b.n.is_empty() && b.p.is_empty()));
    }
    // ... and on 250 Hz ran at about half its frequency with two IO5N pulses
    // a period (the window was ended there).
    let v = at(250.0);
    assert_eq!(v.len(), 5);
    for b in v {
        let p_per = (mid(*b.p.last().unwrap()) - mid(b.p[0])) / (b.p.len() - 1) as f64;
        let f_out = 1.0 / (p_per * b.dt) / b.clock_hz;
        assert!(f_out > 0.0050 && f_out < 0.0056, "{}: {f_out}", b.label);
        let pulses = b.n.len() as f64 / b.p.len() as f64;
        assert!(pulses > 1.7 && pulses < 2.5, "{}: {pulses}", b.label);
    }
    // Window 5, leakQ40: the same codes in CAB2. The scan's burst, 7 s after
    // the clock went from 4 MHz to 62.7 Hz, read 1.3 % below the 4 MHz ratio;
    // every later burst was within 0.4 % of it on every clock.
    let w5: Vec<&Burst> = bursts.iter().filter(|b| b.window == 5).collect();
    assert!(w5.iter().all(|b| b.design == "leakQ40"));
    assert_eq!(w5.len(), 65);
    for b in &w5 {
        let tol = if b.label.starts_with("scan") {
            0.02
        } else {
            0.0045
        };
        assert!(b.n.len() >= 3, "{}", b.label);
        assert!(
            (ratio(b) / 0.01004 - 1.0).abs() < tol,
            "{}: {}",
            b.label,
            ratio(b)
        );
    }
    // On 62.7 Hz the input sat at 0.01001 of the clock: within 0.1 % of
    // 1/100, so its edges fell on the same clock phases period after period.
    for b in w5
        .iter()
        .filter(|b| (b.clock_hz - CLOCKS[3]).abs() < 0.5 && !b.label.starts_with("scan"))
    {
        assert!((ratio(b) / 0.01 - 1.0).abs() < 0.002, "{}", b.label);
    }
}

#[test]
fn filter_lag_and_gain_follow_the_model_down_to_62_hz() {
    let bursts = bursts();
    for b in bursts
        .iter()
        .filter(|b| b.period().is_some() && b.p.len() >= 8)
    {
        if b.window == 5 || (b.clock_hz - 1000.0).abs() < 0.5 {
            assert!(b.lag().1 > 0.999, "{}", b.label);
        }
    }
    let g = groups(&bursts);
    let d = diffs(&g);
    // Window 4 at 1 kHz plus window 5 on four clocks, three settings, two
    // thresholds.
    assert_eq!(d.len(), 3 * 2 * 5);
    for (w, f_clk, cfg, c1, meas, model, _) in &d {
        let resid = meas - model;
        let slow = *f_clk < 100.0;
        let tol = match (*w, cfg.as_str(), slow) {
            // The CAB3 input (window 4) ran 6 % slow; B reads its crest 2
            // degrees apart at the two thresholds there.
            (4, "B", _) => 2.0,
            // On 62.7 Hz the input's edges did not dither across clock ticks
            // (above): each burst's crest is quantised to the clock.
            (_, _, true) => 1.2,
            _ => 0.6,
        };
        assert!(
            resid.abs() < tol,
            "window {w} {f_clk} Hz {cfg} C1 {c1:02X}: {meas} vs {model}"
        );
    }
    // Amplitude against C at the same clock: within 1 % of the model (B 1.5 %)
    // on dithered clocks, within 6 % on 62.7 Hz.
    for (w, clk) in [(4u8, 1000u64), (5, 1000), (5, 250), (5, 125), (5, 63)] {
        let (a_c, _) = amplitude(&g, w, clk, "C");
        let f_clk = CLOCKS
            .iter()
            .copied()
            .find(|f| f.round() as u64 == clk)
            .unwrap();
        let f_in = g[&(w, clk, "C".to_string(), 0x20)].2;
        for cfg in ["A", "M", "B"] {
            let (a, _) = amplitude(&g, w, clk, cfg);
            let model = setting(cfg).magnitude(f_in, f_clk) / setting("C").magnitude(f_in, f_clk);
            let err = a / a_c / model - 1.0;
            let tol = match (clk, cfg) {
                (63, _) => 0.06,
                (_, "B") => 0.015,
                _ => 0.01,
            };
            assert!(err.abs() < tol, "window {w} {clk} Hz {cfg}: {err}");
        }
    }
}

#[test]
fn no_cout_like_leak_on_slow_clocks() {
    let g = groups(&bursts());
    let d = diffs(&g);
    // A leak of G Cout-units x Hz adds x = G / f_clk to Cout: it moves
    // lag(A) - lag(C) by about -25 degrees per unit of x and lag(M) - lag(C)
    // by about -12 (C itself hardly moves). Fit residual = sens (p + G / f)
    // with a clock-independent parasitic p per setting.
    let fit = |cfgs: &[&str]| {
        let rows: Vec<(Vec<f64>, f64)> = d
            .iter()
            .filter(|r| cfgs.contains(&r.2.as_str()))
            .map(|(_, f_clk, cfg, _, meas, model, sens)| {
                let mut x: Vec<f64> = cfgs
                    .iter()
                    .map(|c| if c == cfg { *sens } else { 0.0 })
                    .collect();
                x.push(sens / f_clk);
                (x, meas - model)
            })
            .collect();
        lstsq(&rows)
    };
    for (cfg, sens) in [("A", -25.4), ("M", -11.6)] {
        for r in d.iter().filter(|r| r.2 == cfg) {
            assert!((r.6 - sens).abs() < 0.2, "{cfg}: {}", r.6);
        }
    }
    let (beta, rms) = fit(&["A", "M"]);
    let leak_g = beta[2];
    // G = 2.1 (A alone 2.5, M alone 0.1); the residuals' rms is 0.35 degrees.
    assert!(leak_g > -1.0 && leak_g < 5.0, "G {leak_g}");
    assert!(rms < 0.5, "{rms}");
    assert!(beta[..2].iter().all(|p| p.abs() < 0.03), "{beta:?}");
    let (a_only, _) = fit(&["A"]);
    let (m_only, _) = fit(&["M"]);
    assert!(a_only[1] > 0.0 && a_only[1] < 5.0, "{a_only:?}");
    assert!(m_only[1].abs() < 5.0, "{m_only:?}");
    // The leak derived from the 9 Dec level fall (13 Cout-units x Hz) would
    // move lag(A) - lag(C) by -5 degrees on 62.7 Hz: the measured move is
    // under 1 degree at both thresholds.
    let slow_a: Vec<&Diff> = d.iter().filter(|r| r.2 == "A" && r.1 < 100.0).collect();
    assert_eq!(slow_a.len(), 2);
    for r in slow_a {
        let predicted = model_diff("A", g[&(5, 63, "C".to_string(), r.3)].2, r.1, 13.0 / r.1) - r.5;
        assert!(predicted < -4.5, "{predicted}");
        assert!((r.4 - r.5) > -1.2, "{}", r.4 - r.5);
    }
    // B (Cint 255, Cout 1: tau 4.07 s on 62.7 Hz) at this input frequency
    // moves only -1.2 degrees per unit of leak; it stays within 0.5 degrees
    // of the model on every clock of window 5.
    for r in d.iter().filter(|r| r.2 == "B" && r.0 == 5) {
        assert!(
            (r.4 - r.5).abs() < 0.55,
            "{} Hz C1 {:02X}: {}",
            r.1,
            r.3,
            r.4 - r.5
        );
    }
}

#[test]
fn leak_windows_stayed_inside_their_guards() {
    let steps = csv("leak_steps_fpaa0.csv");
    for w in ["4", "5"] {
        let s: Vec<&Vec<String>> = steps.iter().filter(|r| r[1] == w).collect();
        assert!(s.len() > 60, "window {w}: {}", s.len());
        let base = num(&s[0][4]);
        let guard = (base + 6.0).min(65.0);
        for r in &s {
            assert_eq!(r[5], "0x0", "{r:?}");
            assert_eq!(r[6], "true", "{r:?}");
            assert!(num(&r[3]) <= guard, "{r:?}");
        }
    }
    let temps = csv("leak_temps_fpaa0.csv");
    assert!(temps.iter().filter(|r| r[1] == "4").count() > 60);
    assert!(temps.iter().filter(|r| r[1] == "5").count() > 130);
    // Every burst logged the SoC temperature before and after: 53.0-59.4 C
    // (the spinning 1 kHz bursts are the warm ones).
    let bursts = bursts();
    let hi = bursts.iter().map(|b| b.temp_c).fold(0.0, f64::max);
    let lo = bursts.iter().map(|b| b.temp_c).fold(f64::MAX, f64::min);
    assert!(lo >= 53.0 && hi <= 59.5, "{lo}-{hi}");
}
