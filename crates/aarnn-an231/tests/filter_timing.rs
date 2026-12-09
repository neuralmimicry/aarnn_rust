// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! FPAASonar's FilterBilinear (FPAA1, CAB4) timed on crowpi2 (9 Dec 2026,
//! `muxP` in `examples/mux_probe.rs`; docs/an231/routing.md, "Timing the
//! filter output"). On a 1 kHz CAB clock (SYS1 250, Clock0 16) an oscillator
//! in CAB3 drives the filter (B29 = 1C). Comparator 4 (IO5N) reads the
//! filter's input (B6 = 08), and Okika's comparator in CAB1 (IO5P) reads the
//! filter's output (A17 = 1D, threshold C1 = 20). Each pin's high intervals
//! come from `pika measure --trace`: the sleep-based spaced sampler takes 400
//! samples a period, and the intervals are debounced over 3 samples.
//!
//! A high interval's midpoint is the crest of the waveform at any threshold.
//! So the delay from IO5N's midpoint to the next IO5P midpoint is the
//! filter's phase lag plus the path's own fixed lag.

use std::collections::BTreeMap;
use std::f64::consts::PI;

use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{BilinearFilter, CabConfig, CabImage};

/// CAB clock of the prescaled chip: 16 MHz / (2 x SYS1 250) / (2 x Clock0 16).
const F_CLK: f64 = 16e6 / (2.0 * 250.0) / (2.0 * 16.0);

fn data(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// The filter as FPAASonar's FPAA1 designs it: Cin 12, Cint 185, Cout 12.
fn design() -> BilinearFilter {
    let text = data("okika_sonar_fpaa1.ahf");
    let stream = ConfigStream::parse(&ahf_bytes(&text).unwrap()).unwrap();
    let chip = ConfigImage::from_frame(&stream.frames[0]).unwrap();
    let cab4 = CabConfig::identify(&CabImage::read(&chip, 4).unwrap()).unwrap();
    BilinearFilter::from_caps(&cab4.caps())
}

struct Trace {
    window: u32,
    label: String,
    cint: u8,
    c1: u8,
    /// Seconds per sample.
    dt: f64,
    /// High intervals (rise, fall), in samples: IO5P (filter output) and
    /// IO5N (filter input).
    p: Vec<(f64, f64)>,
    n: Vec<(f64, f64)>,
}

fn traces() -> Vec<Trace> {
    let mut out: BTreeMap<(u32, String), Trace> = BTreeMap::new();
    for line in data("sweeps/filter_timing_fpaa0.csv").lines().skip(1) {
        let r: Vec<&str> = line.split(',').collect();
        let window: u32 = r[0].parse().unwrap();
        let t = out.entry((window, r[1].into())).or_insert_with(|| Trace {
            window,
            label: r[1].into(),
            cint: u8::from_str_radix(r[2], 16).unwrap(),
            c1: u8::from_str_radix(r[3], 16).unwrap(),
            dt: r[4].parse::<f64>().unwrap() / r[5].parse::<f64>().unwrap(),
            p: Vec::new(),
            n: Vec::new(),
        });
        let edges = (r[7].parse().unwrap(), r[8].parse().unwrap());
        match r[6] {
            "16" => t.p.push(edges),
            "17" => t.n.push(edges),
            pin => panic!("pin {pin}"),
        }
    }
    out.into_values().collect()
}

fn mid((rise, fall): (f64, f64)) -> f64 {
    0.5 * (rise + fall)
}

impl Trace {
    /// IO5N's period in samples.
    fn period(&self) -> f64 {
        let first = mid(self.n[0]);
        let last = mid(*self.n.last().unwrap());
        (last - first) / (self.n.len() - 1) as f64
    }

    fn freq(&self) -> f64 {
        1.0 / (self.period() * self.dt)
    }

    /// Lag (degrees, 0..360) of IO5P's midpoints behind the IO5N midpoint
    /// before each. It is the circular mean, returned with the resultant
    /// length (1 = every period agrees).
    fn lag(&self) -> (f64, f64) {
        let per = self.period();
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
        assert!(k >= 10.0, "{}: {k} periods", self.label);
        (
            s.atan2(c).to_degrees().rem_euclid(360.0),
            (s * s + c * c).sqrt() / k,
        )
    }
}

fn mean(v: &[f64]) -> f64 {
    assert!(!v.is_empty());
    v.iter().sum::<f64>() / v.len() as f64
}

#[test]
fn filter_lag_follows_its_integrating_capacitor() {
    let design = design();
    assert_eq!((design.cin, design.cint, design.cout), (12, 185, 12));
    // Window 3: Cint (bank 09 byte 5) at 46, 92 and 255, each healed to 185.
    // The burst at 255's heal was not taken: the temperature guard ended the
    // window there.
    let w3: Vec<Trace> = traces().into_iter().filter(|t| t.window == 3).collect();
    assert_eq!(w3.len(), 14);
    let base_f = mean(&w3.iter().map(Trace::freq).collect::<Vec<_>>());
    let mut by_cint: BTreeMap<u8, Vec<f64>> = BTreeMap::new();
    for t in &w3 {
        assert_eq!(t.c1, 0x20);
        // The filter does not move its input: one frequency throughout,
        // 9.51 Hz. That is 5 % below the 4 MHz ratio (40.17 kHz), a slow
        // clock drift of the CAB3 oscillator.
        assert!((t.freq() / base_f - 1.0).abs() < 0.002, "{}", t.label);
        assert!((base_f - 9.51).abs() < 0.02, "{base_f}");
        // Output and input stay locked over every period.
        let (lag, r) = t.lag();
        assert!(r > 0.999, "{}: {r}", t.label);
        by_cint.entry(t.cint).or_default().push(lag);
    }
    let base = mean(&by_cint[&185]);
    let model_lag = |cint: u8| {
        -BilinearFilter { cint, ..design }
            .phase(base_f, F_CLK)
            .to_degrees()
    };
    // Repeats, and the healed reads after each poke, within 0.5 degrees.
    for (cint, lags) in &by_cint {
        let m = mean(lags);
        assert!(lags.iter().all(|l| (l - m).abs() < 0.5), "{cint}: {lags:?}");
    }
    assert_eq!(by_cint[&185].len(), 5, "3 base reads and 2 heals");
    // The lag moves with Cint as the model's does: within 1 degree and 4 %
    // of the model's shift. The model has no fitted parameter.
    let mut offsets = Vec::new();
    for (cint, lags) in &by_cint {
        let shift = mean(lags) - base;
        let model = model_lag(*cint) - model_lag(185);
        assert!(
            (shift - model).abs() < 1.0,
            "Cint {cint}: {shift} vs {model}"
        );
        assert!((shift - model).abs() <= 0.04 * model.abs() + 1e-9);
        offsets.push(mean(lags) - model_lag(*cint));
    }
    // From Cint 46 to 255 the lag spans 14.5-52.4 degrees of the model:
    // tau 4.3-21.8 ms at this clock.
    assert!((model_lag(46) - 14.5).abs() < 0.1 && (model_lag(255) - 52.4).abs() < 0.1);
    // What remains is a constant lag of the path: an inversion (180 degrees)
    // plus about 4 degrees, about 1.2 CAB clock periods at 9.51 Hz.
    let offset = mean(&offsets);
    assert!(
        offsets.iter().all(|o| (o - offset).abs() < 0.6),
        "{offsets:?}"
    );
    assert!(offset > 182.0 && offset < 186.0, "{offset}");
    let clocks = (offset - 180.0) / 360.0 * F_CLK / base_f;
    assert!(clocks > 0.9 && clocks < 1.5, "{clocks}");
}

#[test]
fn threshold_sweep_reads_the_filter_output_as_a_sine() {
    // Window 4: comparator 1's threshold C1 (bank 03 byte 1) at seven values,
    // each healed to 20, Cint at the design value. This is an
    // equivalent-time readout: at a threshold L the output is above L for a
    // half-width h either side of its crest. A sine A cos(theta) + offset
    // gives L = offset + A cos(h), a straight line in cos(h).
    let w4: Vec<Trace> = traces().into_iter().filter(|t| t.window == 4).collect();
    assert_eq!(w4.len(), 8);
    let mut pts = Vec::new();
    let mut centres = Vec::new();
    for t in &w4 {
        assert_eq!(t.cint, 185);
        let per = t.period();
        let h: Vec<f64> = t.p.iter().map(|&(r, f)| PI * (f - r) / per).collect();
        let h = mean(&h);
        pts.push((f64::from(t.c1), h.cos()));
        let (centre, r) = t.lag();
        assert!(r > 0.999, "{}", t.label);
        centres.push((t.c1, centre));
    }
    // Least squares L = offset + A x.
    let n = pts.len() as f64;
    let mx = pts.iter().map(|p| p.1).sum::<f64>() / n;
    let my = pts.iter().map(|p| p.0).sum::<f64>() / n;
    let sxy: f64 = pts.iter().map(|p| (p.1 - mx) * (p.0 - my)).sum();
    let sxx: f64 = pts.iter().map(|p| (p.1 - mx).powi(2)).sum();
    let a = sxy / sxx;
    let offset = my - a * mx;
    // Thresholds from 0.09 to 0.71 of the amplitude all sit on one sine:
    // the largest residual is 0.57 % of the amplitude.
    let span: Vec<f64> = pts.iter().map(|p| (p.0 - offset) / a).collect();
    assert!(
        span.iter().cloned().fold(f64::MAX, f64::min) < 0.1,
        "{span:?}"
    );
    assert!(span.iter().cloned().fold(0.0, f64::max) > 0.7, "{span:?}");
    for (l, x) in &pts {
        let resid = (l - offset - a * x) / a;
        assert!(resid.abs() < 0.0075, "C1 {l}: {resid}");
    }
    // The amplitude is 279 C1 units (the design's C1 = BD sits at 0.68 of
    // it). The threshold is not quite proportional to C1: the line misses
    // the origin by about 3 % of the amplitude, a comparator or output
    // offset.
    assert!((a - 279.0).abs() < 3.0, "{a}");
    assert!(offset < -5.0 && offset > -13.0, "{offset}");
    // The crest's phase holds within 1.5 degrees at every threshold, and the
    // base threshold reads the same lag as in window 3 (227.5 degrees).
    let lo = centres.iter().map(|c| c.1).fold(f64::MAX, f64::min);
    let hi = centres.iter().map(|c| c.1).fold(0.0, f64::max);
    assert!(hi - lo < 1.5, "{centres:?}");
    for (_, centre) in centres.iter().filter(|c| c.0 == 0x20) {
        assert!((centre - 227.5).abs() < 0.5, "{centre}");
    }
}
