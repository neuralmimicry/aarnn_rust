// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Visual-pathway probe: drives the biomimetic eye-to-brain pathways of
//! `aarnn-pathways` with analytic scenes, without a simulator, and closes
//! the loop through simple body models.
//!
//! * NAO (primate): ganglion-cell centre-surround and ON/OFF (spots and
//!   annuli), ON-OFF direction selectivity (moving bars), LGN and V1
//!   orientation tuning (drifting gratings), and superior-colliculus head
//!   orienting (object appears; head servo follows the HeadYaw/HeadPitch
//!   position code).
//! * Hexapod (insect): T4/T5 direction selectivity and HS/VS (moving
//!   gratings), LPLC2/LC4 looming, LC10a small objects, and the steering
//!   loops (optomotor following, object turning, looming escape) with body
//!   yaw driven by the steer.left/steer.right outputs.
//!
//! Each 2 ms frame: every receptor samples the scene over its aperture,
//! adapts (cone / R1-6 transduction) and emits pulse-density events; the
//! runner takes two `step_sync(1.0)` substeps with the events on the first,
//! as the MuJoCo/Webots frame contract does. Nothing here touches the
//! production path.
//!
//! Needs `growth3d`: without it the runtime ignores per-type biology
//! (presets, graded cells, tonic currents, kernel taus) and every cell runs
//! the template's global parameters.
//!
//! cargo run --release --features growth3d,morpho --example visual_pathway_probe -- \
//!   --template ../aarnn_rust/network.json --body nao --depth core \
//!   --tests retina,ds,orientation,sc --out target/pathway-probe
use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::PathBuf;
use std::time::Instant;

use aarnn_pathways::fragment::{Fragment, release_tonic};
use aarnn_pathways::framework::{self, BodySpec, PathwayDepth, PathwayKind};
use aarnn_pathways::lattice::angle_between;
use aarnn_pathways::snapshot::{self, SnapshotSpec, joint_range_deg};
use aarnn_pathways::transduction::{Cone, InsectPhotoreceptor, PulseDensity};
use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
use aarnn_rust::runner::Runner;
use aarnn_rust::sim::{Learning, NeuronModel};
use serde_json::{Value, json};

const FRAME_S: f64 = 0.002;
const BG: f64 = 1.0;

enum Photo {
    Cone(Cone),
    Insect(InsectPhotoreceptor),
}

struct Receptor {
    az: f64,
    el: f64,
    /// Radius of the six outer aperture samples (deg), ~1 sigma.
    r: f64,
    photo: Photo,
    pd: PulseDensity,
}

struct Sim {
    runner: Runner,
    receptors: Vec<Receptor>,
    index: HashMap<String, usize>,
    graded: Vec<bool>,
    spikes: Vec<i8>,
    zeros: Vec<i8>,
    counts: Vec<u32>,
    release: Vec<f64>,
    frames: u32,
    net_ns: u128,
    sample_ns: u128,
    total_frames: u64,
}

impl Sim {
    fn new(runner: Runner, frag: &Fragment) -> Self {
        let receptors: Vec<Receptor> = frag
            .sensors
            .iter()
            .map(|s| {
                let g = |k: &str| s.spec.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                let fwhm = g("aperture_fwhm_deg")
                    .max(g("acceptance_fwhm_deg"))
                    .max(0.2);
                let model = s.spec.get("model").and_then(Value::as_str).unwrap_or("");
                Receptor {
                    az: g("az_deg"),
                    el: g("el_deg"),
                    r: fwhm / 2.355,
                    photo: if model == "cone" {
                        Photo::Cone(Cone::default())
                    } else {
                        Photo::Insect(InsectPhotoreceptor::default())
                    },
                    pd: PulseDensity::default(),
                }
            })
            .collect();
        let n = frag.cells.len();
        let graded = runner
            .graded_release_h(0)
            .iter()
            .take(n)
            .map(Option::is_some)
            .collect();
        let s = receptors.len();
        Self {
            runner,
            receptors,
            index: frag
                .cells
                .iter()
                .enumerate()
                .map(|(i, c)| (c.name.clone(), i))
                .collect(),
            graded,
            spikes: vec![0; s],
            zeros: vec![0; s],
            counts: vec![0; n],
            release: vec![0.0; n],
            frames: 0,
            net_ns: 0,
            sample_ns: 0,
            total_frames: 0,
        }
    }

    /// One 2 ms frame with the head-frame scene `scene(az, el)`; returns the
    /// output activations.
    fn frame(&mut self, scene: &dyn Fn(f64, f64) -> f64) -> Vec<f64> {
        let t0 = Instant::now();
        for (k, r) in self.receptors.iter_mut().enumerate() {
            let c = r.el.to_radians().cos().max(0.2);
            let mut lum = 0.4 * scene(r.az, r.el);
            for j in 0..6 {
                let th = j as f64 * PI / 3.0;
                lum += 0.1 * scene(r.az + r.r * th.cos() / c, r.el + r.r * th.sin());
            }
            let v = match &mut r.photo {
                Photo::Cone(p) => p.step(lum, FRAME_S),
                Photo::Insect(p) => p.step(lum, FRAME_S),
            };
            self.spikes[k] = i8::from(r.pd.step(v));
        }
        let t1 = Instant::now();
        self.runner.step_sync(1.0, Some(self.spikes.as_slice()));
        self.accumulate();
        self.runner.step_sync(1.0, Some(self.zeros.as_slice()));
        self.accumulate();
        for (j, r) in self
            .runner
            .graded_release_h(0)
            .iter()
            .enumerate()
            .take(self.release.len())
        {
            if let Some(x) = r {
                self.release[j] += x;
            }
        }
        self.sample_ns += (t1 - t0).as_nanos();
        self.net_ns += t1.elapsed().as_nanos();
        self.frames += 1;
        self.total_frames += 1;
        self.runner
            .graded_activation_o()
            .iter()
            .map(|x| x.unwrap_or(0.0))
            .collect()
    }

    fn accumulate(&mut self) {
        // Growth may add cells after the designed ones; they are not probed.
        for (j, s) in self.runner.last_spk_h[0]
            .iter()
            .enumerate()
            .take(self.counts.len())
        {
            if *s != 0 {
                self.counts[j] += 1;
            }
        }
    }

    fn reset(&mut self) {
        self.counts.fill(0);
        self.release.fill(0.0);
        self.frames = 0;
    }

    /// Spike rate (Hz) of a spiking cell or mean release (0..1) of a graded
    /// cell since the last reset.
    fn rate(&self, name: &str) -> f64 {
        let Some(&j) = self.index.get(name) else {
            return f64::NAN;
        };
        let f = self.frames.max(1) as f64;
        if self.graded[j] {
            self.release[j] / f
        } else {
            self.counts[j] as f64 / (f * FRAME_S)
        }
    }

    /// Current release of a graded cell, or 1.0 if a spiking cell fired in
    /// the last frame's second step.
    fn now(&self, name: &str) -> f64 {
        let Some(&j) = self.index.get(name) else {
            return f64::NAN;
        };
        if self.graded[j] {
            self.runner
                .graded_release_h(0)
                .get(j)
                .copied()
                .flatten()
                .unwrap_or(f64::NAN)
        } else {
            f64::from(self.runner.last_spk_h[0].get(j).copied().unwrap_or(0) != 0)
        }
    }

    fn run(&mut self, ms: f64, scene: &dyn Fn(f64, f64, f64) -> f64) {
        let n = (ms / 2.0).round() as usize;
        for i in 0..n {
            let t = i as f64 * FRAME_S;
            self.frame(&|az, el| scene(az, el, t));
        }
    }

    fn rates(&self, names: &[String]) -> Vec<f64> {
        names.iter().map(|n| self.rate(n)).collect()
    }
}

fn mean(xs: &[f64]) -> f64 {
    let v: Vec<f64> = xs.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        f64::NAN
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

fn median(xs: &[f64]) -> f64 {
    let mut v: Vec<f64> = xs.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn attr(frag: &Fragment, name: &str, k: &str) -> f64 {
    frag.cell_ref(name)
        .and_then(|c| c.attr_f64(k))
        .unwrap_or(f64::NAN)
}

fn names(frag: &Fragment, prefix: &str) -> Vec<String> {
    frag.cells_with_prefix(prefix)
        .map(|c| c.name.clone())
        .collect()
}

/// Cell of `prefix` nearest to (az, el).
fn nearest(frag: &Fragment, prefix: &str, az: f64, el: f64) -> Option<String> {
    frag.cells_with_prefix(prefix)
        .filter_map(|c| {
            Some((
                c.name.clone(),
                angle_between((c.attr_f64("az_deg")?, c.attr_f64("el_deg")?), (az, el)),
            ))
        })
        .min_by(|a, b| a.1.partial_cmp(&b.1).unwrap())
        .map(|x| x.0)
}

fn in_disk(az: f64, el: f64, c: (f64, f64), r: f64) -> bool {
    angle_between((az, el), c) <= r
}

/// Tangent-plane offsets (deg) of (az, el) from `o`.
fn tangent(az: f64, el: f64, o: (f64, f64)) -> (f64, f64) {
    ((az - o.0) * el.to_radians().cos(), el - o.1)
}

// ------------------------------------------------------------------ NAO

fn retina_tests(sim: &mut Sim, frag: &Fragment, fovea: (f64, f64), quick: bool) -> Value {
    let ecc = 8.0;
    let site = (fovea.0 + ecc, fovea.1 - 2.0);
    let cells: Vec<String> = [
        "vis.retina.RGC_midget_ON.",
        "vis.retina.RGC_midget_OFF.",
        "vis.retina.RGC_parasol_ON.",
        "vis.retina.RGC_parasol_OFF.",
    ]
    .iter()
    .filter_map(|p| nearest(frag, p, site.0, site.1))
    .collect();
    let radii: &[f64] = if quick {
        &[0.5, 2.0, 6.0, 14.0]
    } else {
        &[0.4, 1.0, 2.0, 3.5, 6.0, 10.0, 16.0]
    };
    let mut rows = Vec::new();
    for cell in &cells {
        let c = (attr(frag, cell, "az_deg"), attr(frag, cell, "el_deg"));
        let mut curve = Vec::new();
        for &pol in &[1.0, -1.0] {
            for &r in radii {
                sim.run(300.0, &|_, _, _| BG);
                sim.reset();
                sim.run(150.0, &|_, _, _| BG);
                let base = sim.rate(cell);
                sim.reset();
                sim.run(300.0, &|az, el, _| {
                    if in_disk(az, el, c, r) {
                        BG * (1.0 + 0.8 * pol)
                    } else {
                        BG
                    }
                });
                let resp = sim.rate(cell) - base;
                curve.push(json!({"polarity": if pol > 0.0 { "light" } else { "dark" }, "radius_deg": r, "base_hz": base, "delta_hz": resp}));
            }
        }
        // Annulus: outside the best centre radius, matching polarity.
        let best = |pol: &str| {
            curve
                .iter()
                .filter(|x| x["polarity"] == pol)
                .max_by(|a, b| {
                    a["delta_hz"]
                        .as_f64()
                        .unwrap()
                        .partial_cmp(&b["delta_hz"].as_f64().unwrap())
                        .unwrap()
                })
                .cloned()
                .unwrap()
        };
        let on_cell = cell.contains("_ON.");
        let pref = if on_cell { "light" } else { "dark" };
        let b = best(pref);
        let r0 = b["radius_deg"].as_f64().unwrap();
        let pol = if on_cell { 1.0 } else { -1.0 };
        sim.run(300.0, &|_, _, _| BG);
        sim.reset();
        sim.run(150.0, &|_, _, _| BG);
        let base = sim.rate(cell);
        sim.reset();
        sim.run(300.0, &|az, el, _| {
            let d = angle_between((az, el), c);
            if d > r0 && d <= 16.0 {
                BG * (1.0 + 0.8 * pol)
            } else {
                BG
            }
        });
        let annulus = sim.rate(cell) - base;
        let largest = curve
            .iter()
            .filter(|x| x["polarity"] == pref)
            .last()
            .and_then(|x| x["delta_hz"].as_f64())
            .unwrap_or(f64::NAN);
        let peak = b["delta_hz"].as_f64().unwrap();
        let opp = best(if on_cell { "dark" } else { "light" })["delta_hz"]
            .as_f64()
            .unwrap();
        let si = if peak > 0.0 {
            (peak - largest) / peak
        } else {
            f64::NAN
        };
        println!(
            "  {cell:<34} pref={pref:<5} peak {peak:>6.1} Hz at r={r0:>4.1} deg, largest {largest:>6.1}, surround suppression {si:>5.2}, opposite-sign best {opp:>6.1}, annulus {annulus:>6.1}"
        );
        rows.push(json!({"cell": cell, "az_deg": c.0, "el_deg": c.1, "preferred_polarity": pref, "peak_delta_hz": peak,
            "peak_radius_deg": r0, "largest_spot_delta_hz": largest, "surround_suppression_index": si,
            "opposite_polarity_best_delta_hz": opp, "annulus_delta_hz": annulus, "curve": curve}));
    }
    json!(rows)
}

fn ds_tests(sim: &mut Sim, frag: &Fragment, quick: bool) -> Value {
    // A bright bar (2 deg wide, full length) sweeps the whole field in each
    // direction at 20 deg/s; every DS cell sees it.
    let speed = 20.0;
    let span = if quick { 50.0 } else { 70.0 };
    let dirs = [
        ("left", (1.0, 0.0)),
        ("right", (-1.0, 0.0)),
        ("up", (0.0, 1.0)),
        ("down", (0.0, -1.0)),
    ];
    let groups: Vec<(&str, Vec<String>)> = dirs
        .iter()
        .map(|(d, _)| (*d, names(frag, &format!("vis.retina.RGC_DS_{d}."))))
        .collect();
    if groups.iter().all(|g| g.1.is_empty()) {
        return json!(null);
    }
    let centre = (0.0, -20.0);
    let mut table = serde_json::Map::new();
    let mut resp: HashMap<(&str, &str), f64> = HashMap::new();
    for (motion, (dx, dy)) in dirs {
        sim.run(300.0, &|_, _, _| BG);
        sim.reset();
        let ms = span / speed * 1000.0;
        sim.run(ms, &|az, el, t| {
            let (x, y) = tangent(az, el, centre);
            let pos = -span / 2.0 + speed * t;
            if ((x * dx + y * dy) - pos).abs() < 1.0 {
                BG * 1.8
            } else {
                BG
            }
        });
        for (cell_dir, cells) in &groups {
            let r = mean(&sim.rates(cells));
            resp.insert((*cell_dir, motion), r);
        }
    }
    for (cell_dir, _) in &groups {
        let opp = match *cell_dir {
            "left" => "right",
            "right" => "left",
            "up" => "down",
            _ => "up",
        };
        let rp = resp[&(*cell_dir, *cell_dir)];
        let rn = resp[&(*cell_dir, opp)];
        let dsi = (rp - rn) / (rp + rn).max(1e-9);
        let row: Vec<String> = dirs
            .iter()
            .map(|(m, _)| format!("{m}:{:.1}", resp[&(*cell_dir, *m)]))
            .collect();
        println!(
            "  RGC_DS_{cell_dir:<6} mean Hz by bar motion [{}]  DSI(pref vs null) = {dsi:.2}",
            row.join(" ")
        );
        table.insert(
            cell_dir.to_string(),
            json!({"by_motion_hz": dirs.iter().map(|(m, _)| (m.to_string(), json!(resp[&(*cell_dir, *m)]))).collect::<serde_json::Map<_,_>>(), "dsi": dsi, "cells": groups.iter().find(|g| g.0 == *cell_dir).map(|g| g.1.len())}),
        );
    }
    Value::Object(table)
}

fn orientation_tests(sim: &mut Sim, frag: &Fragment, fovea: (f64, f64), quick: bool) -> Value {
    let simple = names(frag, "vis.v1.L4C");
    let simple: Vec<String> = simple
        .into_iter()
        .filter(|n| n.contains("_simple_"))
        .collect();
    let complex: Vec<String> = frag
        .cells_with_prefix("vis.v1.")
        .filter(|c| c.name.contains("_complex."))
        .map(|c| c.name.clone())
        .collect();
    let lgn = names(frag, "vis.lgn.");
    let lgn: Vec<String> = lgn
        .into_iter()
        .filter(|n| !n.contains("interneuron"))
        .collect();
    if simple.is_empty() {
        return json!(null);
    }
    let mut lambdas: Vec<f64> = simple
        .iter()
        .map(|n| attr(frag, n, "lambda_deg"))
        .filter(|x| x.is_finite())
        .collect();
    lambdas.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let q = |p: f64| lambdas[((lambdas.len() - 1) as f64 * p) as usize];
    let sf: Vec<f64> = if quick {
        vec![q(0.5)]
    } else {
        vec![q(0.2), q(0.5), q(0.8)]
    };
    let thetas: Vec<f64> = (0..8).map(|i| i as f64 * 22.5).collect();
    let all: Vec<String> = simple.iter().chain(&complex).chain(&lgn).cloned().collect();
    // rates[cell][sf][theta]
    let mut rates = vec![vec![vec![0.0; thetas.len()]; sf.len()]; all.len()];
    let tf = 2.0;
    for (si, &lambda) in sf.iter().enumerate() {
        for (ti, &theta) in thetas.iter().enumerate() {
            // Stripes along theta, drifting across them.
            let ph = (theta + 90.0).to_radians();
            sim.run(300.0, &|az, el, t| {
                let (x, y) = tangent(az, el, fovea);
                BG * (1.0
                    + 0.8 * (2.0 * PI * ((x * ph.cos() + y * ph.sin()) / lambda - tf * t)).sin())
            });
            sim.reset();
            sim.run(if quick { 600.0 } else { 1000.0 }, &|az, el, t| {
                let (x, y) = tangent(az, el, fovea);
                let t = t + 0.3;
                BG * (1.0
                    + 0.8 * (2.0 * PI * ((x * ph.cos() + y * ph.sin()) / lambda - tf * t)).sin())
            });
            for (ci, c) in all.iter().enumerate() {
                rates[ci][si][ti] = sim.rate(c);
            }
        }
    }
    let mut stage_osi: HashMap<&str, Vec<f64>> = HashMap::new();
    let mut err = Vec::new();
    let mut curves = Vec::new();
    for (ci, c) in all.iter().enumerate() {
        // The SF nearest the cell's own period (LGN: the best-driven SF).
        let si = if let Some(l) = Some(attr(frag, c, "lambda_deg")).filter(|x| x.is_finite()) {
            (0..sf.len())
                .min_by(|a, b| {
                    (sf[*a] / l)
                        .ln()
                        .abs()
                        .partial_cmp(&(sf[*b] / l).ln().abs())
                        .unwrap()
                })
                .unwrap()
        } else {
            (0..sf.len())
                .max_by(|a, b| {
                    rates[ci][*a]
                        .iter()
                        .sum::<f64>()
                        .partial_cmp(&rates[ci][*b].iter().sum::<f64>())
                        .unwrap()
                })
                .unwrap()
        };
        let r = &rates[ci][si];
        let tot: f64 = r.iter().sum();
        if tot * (if quick { 0.6 } else { 1.0 }) < 2.0 * thetas.len() as f64 * 0.5 {
            continue; // fewer than ~1 spike per condition
        }
        let (mut re, mut im) = (0.0, 0.0);
        for (ti, th) in thetas.iter().enumerate() {
            re += r[ti] * (2.0 * th.to_radians()).cos();
            im += r[ti] * (2.0 * th.to_radians()).sin();
        }
        let osi = (re * re + im * im).sqrt() / tot.max(1e-9);
        let pref = (0.5 * im.atan2(re).to_degrees()).rem_euclid(180.0);
        let stage = if c.contains("_simple_") {
            "v1_simple"
        } else if c.contains("_complex.") {
            "v1_complex"
        } else {
            "lgn_relay"
        };
        stage_osi.entry(stage).or_default().push(osi);
        let designed = attr(frag, c, "orientation_deg");
        if designed.is_finite() && osi > 0.15 {
            err.push(((pref - designed + 90.0).rem_euclid(180.0) - 90.0).abs());
        }
        if curves.len() < 400 {
            curves.push(json!({"cell": c, "osi": osi, "preferred_deg": pref, "designed_deg": designed, "rates": r}));
        }
    }
    let mut summary = serde_json::Map::new();
    for (stage, v) in &stage_osi {
        let frac = v.iter().filter(|x| **x > 0.3).count() as f64 / v.len().max(1) as f64;
        println!(
            "  {stage:<11} responsive cells {:>5}  median OSI {:.2}  OSI>0.3: {:.0} %",
            v.len(),
            median(v),
            100.0 * frac
        );
        summary.insert(
            stage.to_string(),
            json!({"responsive": v.len(), "median_osi": median(v), "frac_osi_gt_0_3": frac}),
        );
    }
    println!(
        "  V1 preferred vs designed orientation: median |error| {:.1} deg over {} tuned cells (chance 45)",
        median(&err),
        err.len()
    );
    json!({"spatial_periods_deg": sf, "temporal_hz": tf, "stages": summary, "median_pref_error_deg": median(&err), "tuned_cells": err.len(), "curves": curves})
}

/// Superior-colliculus orienting: an object appears; the head servo follows
/// the HeadYaw / HeadPitch position code. Returns per-trial traces.
fn sc_tests(sim: &mut Sim, body: &BodySpec, fovea: (f64, f64), quick: bool) -> Value {
    let joints: Vec<[f64; 2]> = body
        .gaze_outputs
        .iter()
        .map(|j| joint_range_deg(j))
        .collect();
    let trials: Vec<(&str, Option<(f64, f64)>, f64)> = vec![
        ("left_dark_18", Some((18.0, fovea.1)), -0.8),
        ("right_dark_18", Some((-18.0, fovea.1)), -0.8),
        ("left_bright_12_down_8", Some((12.0, fovea.1 - 8.0)), 0.8),
        ("no_object", None, 0.0),
    ];
    let mut out = Vec::new();
    for (name, obj, contrast) in trials {
        let (mut yaw, mut pitch) = (0.0f64, 0.0f64);
        // Settle with the head at rest.
        sim.run(400.0, &|_, _, _| BG);
        let frames = if quick { 1200 } else { 2000 };
        let mut trace = Vec::new();
        let mut first_move_ms = None;
        let d0 = obj.map(|o| angle_between(o, fovea));
        for i in 0..frames {
            let t = i as f64 * FRAME_S;
            let on = t >= 0.2;
            let (y0, p0) = (yaw, pitch);
            let world = |az: f64, el: f64| -> f64 {
                match obj {
                    Some(o) if on && in_disk(az, el, o, 3.0) => BG * (1.0 + contrast),
                    _ => BG,
                }
            };
            // Head frame -> world: yaw adds azimuth, pitch (down +) lowers it.
            let outs = sim.frame(&|az, el| world(az + y0, el - p0));
            let target: Vec<f64> = outs
                .iter()
                .zip(&joints)
                .map(|(r, [lo, hi])| lo + r * (hi - lo))
                .collect();
            // NAO head servo: first order (tau 50 ms), 300 deg/s limit.
            let step = |a: &mut f64, tgt: f64| {
                let v = ((tgt - *a) / 0.05).clamp(-300.0, 300.0);
                *a += v * FRAME_S;
            };
            step(&mut yaw, target[0]);
            step(&mut pitch, target[1]);
            if first_move_ms.is_none() && t >= 0.2 && ((yaw).abs() > 2.0 || (pitch).abs() > 2.0) {
                first_move_ms = Some((t - 0.2) * 1000.0);
            }
            if i % 25 == 0 {
                let err = obj.map(|o| angle_between((o.0 - yaw, o.1 + pitch), fovea));
                trace.push(
                    json!({"t_ms": t * 1000.0, "yaw_deg": yaw, "pitch_deg": pitch, "err_deg": err}),
                );
            }
        }
        let d1 = obj.map(|o| angle_between((o.0 - yaw, o.1 + pitch), fovea));
        let toward = obj.map(|o| (o.0 - 0.0).signum() == yaw.signum() && yaw.abs() > 2.0);
        println!(
            "  {name:<22} final yaw {yaw:>6.1} deg pitch {pitch:>6.1} deg; object-to-fovea {} -> {} deg; turned toward: {}; latency {}",
            d0.map_or("-".into(), |x| format!("{x:.1}")),
            d1.map_or("-".into(), |x| format!("{x:.1}")),
            toward.map_or("-".into(), |x| x.to_string()),
            first_move_ms.map_or("-".into(), |x| format!("{x:.0} ms"))
        );
        out.push(json!({"trial": name, "object": obj, "contrast": contrast, "final_yaw_deg": yaw, "final_pitch_deg": pitch,
            "initial_error_deg": d0, "final_error_deg": d1, "turned_toward": toward, "latency_ms": first_move_ms, "trace": trace}));
    }
    json!(out)
}

// ------------------------------------------------------------------ hexapod

fn square_grating(x: f64, period: f64) -> f64 {
    if (x / period).rem_euclid(1.0) < 0.5 {
        0.4
    } else {
        1.6
    }
}

fn insect_motion_tests(sim: &mut Sim, frag: &Fragment, quick: bool) -> Value {
    // Square-wave grating, 20 deg period at 2 Hz (40 deg/s), each world
    // direction. +az motion is front-to-back for the left eye.
    let motions = [
        ("+az", (1.0, 0.0)),
        ("-az", (-1.0, 0.0)),
        ("up", (0.0, 1.0)),
        ("down", (0.0, -1.0)),
    ];
    let subtypes = ["T4a", "T4b", "T4c", "T4d", "T5a", "T5b", "T5c", "T5d"];
    let tang = ["HS", "HSN", "HSE", "HSS", "VS", "VS1", "VS2", "VS3"];
    let mut res = serde_json::Map::new();
    let mut table: HashMap<(String, String, String), f64> = HashMap::new();
    for (m, (dx, dy)) in motions {
        sim.run(300.0, &|_, _, _| BG);
        sim.reset();
        let scene = |az: f64, el: f64, t: f64| {
            let (x, y) = (az * el.to_radians().cos(), el);
            square_grating(x * dx + y * dy - 40.0 * t, 20.0)
        };
        if let Ok(col) = std::env::var("PROBE_TRACE") {
            // Time course of one left-eye column (release / spikes per 10 ms).
            let cells: Vec<String> = [
                "lamina.L1",
                "medulla.Mi1",
                "medulla.Mi4",
                "medulla.Tm1",
                "medulla.Tm9",
                "lobula_plate.T4a",
                "lobula_plate.T4b",
                "lobula_plate.T5a",
                "lobula_plate.T5b",
            ]
            .iter()
            .map(|c| format!("vis.{c}.l{col}"))
            .collect();
            let mut acc = vec![0.0; cells.len()];
            for i in 0..250 {
                let t = i as f64 * FRAME_S;
                sim.frame(&|az, el| scene(az, el, t));
                for (a, c) in acc.iter_mut().zip(&cells) {
                    *a += sim.now(c);
                }
                if i % 5 == 4 {
                    let row: Vec<String> = acc.iter().map(|a| format!("{:.2}", a / 5.0)).collect();
                    println!("  trace[{m}] t={:>3.0}ms {}", t * 1e3, row.join(" "));
                    acc.fill(0.0);
                }
            }
            sim.reset();
        }
        sim.run(if quick { 600.0 } else { 1000.0 }, &scene);
        let stages = [
            "lamina.L1",
            "lamina.L2",
            "lamina.L3",
            "medulla.Mi1",
            "medulla.Mi4",
            "medulla.Tm1",
            "medulla.Tm9",
        ];
        let row: Vec<String> = stages
            .iter()
            .map(|st| {
                format!(
                    "{st}={:.2}",
                    mean(&sim.rates(&names(frag, &format!("vis.{st}."))))
                )
            })
            .collect();
        println!("  [{m}] {}", row.join(" "));
        for eye in ["l", "r"] {
            for s in subtypes.iter().chain(&tang) {
                let cells = names(frag, &format!("vis.lobula_plate.{s}.{eye}"));
                if !cells.is_empty() {
                    table.insert(
                        (s.to_string(), eye.to_string(), m.to_string()),
                        mean(&sim.rates(&cells)),
                    );
                }
            }
        }
    }
    for eye in ["l", "r"] {
        let ftb = if eye == "l" { "+az" } else { "-az" };
        let btf = if eye == "l" { "-az" } else { "+az" };
        for s in subtypes.iter().chain(&tang) {
            if !table.contains_key(&(s.to_string(), eye.to_string(), "up".to_string())) {
                continue;
            }
            let g = |m: &str| table[&(s.to_string(), eye.to_string(), m.to_string())];
            let (pd, nd) = match s.chars().last().unwrap() {
                'a' => (ftb, btf),
                'b' => (btf, ftb),
                'c' => ("up", "down"),
                'd' => ("down", "up"),
                _ if s.starts_with("HS") => (ftb, btf),
                _ => ("down", "up"),
            };
            let dsi = (g(pd) - g(nd)) / (g(pd).abs() + g(nd).abs()).max(1e-9);
            let row: Vec<String> = motions
                .iter()
                .map(|(m, _)| format!("{m}:{:.2}", g(m)))
                .collect();
            println!(
                "  {s:<4} eye {eye}  [{}]  preferred {pd}  DSI {dsi:.2}",
                row.join(" ")
            );
            res.insert(
                format!("{s}.{eye}"),
                json!({"by_motion": motions.iter().map(|(m, _)| (m.to_string(), json!(g(m)))).collect::<serde_json::Map<_,_>>(), "preferred": pd, "dsi": dsi}),
            );
        }
    }
    Value::Object(res)
}

struct HexOut {
    steer_l: usize,
    steer_r: usize,
    escape: usize,
    backup: usize,
    approach: usize,
}

fn hex_outputs(labels: &[String]) -> HexOut {
    let f = |n: &str| labels.iter().position(|x| x == n).unwrap();
    HexOut {
        steer_l: f("steer.left"),
        steer_r: f("steer.right"),
        escape: f("escape"),
        backup: f("backup"),
        approach: f("approach"),
    }
}

/// Insect object responses and steering loops. Body yaw rate (deg/s) =
/// 300 x (steer.left - steer.right) pulse density, positive = turn left.
fn insect_object_tests(sim: &mut Sim, frag: &Fragment, labels: &[String], quick: bool) -> Value {
    let o = hex_outputs(labels);
    let probe_cells = [
        "vis.lobula.LPLC2.l",
        "vis.lobula.LPLC2.r",
        "vis.lobula.LC4.l",
        "vis.lobula.LC4.r",
        "vis.lobula.LC10a.l",
        "vis.lobula.LC10a.r",
        "vis.lobula.LC11.l",
        "vis.lobula.LC11.r",
        "loco.dn.DNp01.l",
        "loco.dn.DNp01.r",
        "loco.dn.DNa02.l",
        "loco.dn.DNa02.r",
        "loco.dn.MDN.l",
        "loco.dn.MDN.r",
        "loco.dn.DNp09.l",
        "loco.dn.DNp09.r",
    ];
    let groups: Vec<(&str, Vec<String>)> =
        probe_cells.iter().map(|p| (*p, names(frag, p))).collect();
    let mut results = serde_json::Map::new();
    let gain = 300.0;
    type World = dyn Fn(f64, f64, f64) -> f64;
    let loom: Box<World> = Box::new(|az, el, t| {
        // Dark disk approaching at r/v = 40 ms, collision at t = 1.0 s,
        // centred 15 deg to the left; size capped at 60 deg.
        let half = (0.04 / (1.0 - t).max(0.01)).atan().to_degrees().min(30.0);
        if in_disk(az, el, (15.0, 0.0), half) {
            0.2
        } else {
            BG
        }
    });
    let recede: Box<World> = Box::new(|az, el, t| {
        let half = (0.04 / (t + 0.04)).atan().to_degrees().min(30.0);
        if in_disk(az, el, (15.0, 0.0), half) {
            0.2
        } else {
            BG
        }
    });
    let small: Box<World> = Box::new(|az, el, t| {
        // 6 deg dark object oscillating 8 deg at 1.5 Hz, 15 deg left.
        let c = (15.0 + 8.0 * (2.0 * PI * 1.5 * t).sin(), 0.0);
        if in_disk(az, el, c, 3.0) { 0.2 } else { BG }
    });
    let wide: Box<World> = Box::new(|az, el, t| {
        let x = az * el.to_radians().cos();
        square_grating(x - 40.0 * t, 20.0)
    });
    let trials: Vec<(&str, &World, f64, bool)> = vec![
        ("loom_left", loom.as_ref(), 1000.0, false),
        ("recede_left", recede.as_ref(), 1000.0, false),
        ("small_object_left", small.as_ref(), 1500.0, false),
        ("wide_field_left_motion", wide.as_ref(), 1500.0, false),
        (
            "closed_loop_small_object_left",
            small.as_ref(),
            if quick { 2000.0 } else { 3000.0 },
            true,
        ),
        (
            "closed_loop_optomotor_left",
            wide.as_ref(),
            if quick { 2000.0 } else { 3000.0 },
            true,
        ),
        ("closed_loop_loom_left", loom.as_ref(), 1000.0, true),
    ];
    for (name, world, ms, closed) in trials {
        sim.run(400.0, &|_, _, _| BG);
        sim.reset();
        let mut yaw = 0.0f64; // body yaw (deg, + left)
        let n = (ms / 2.0) as usize;
        let mut outs_sum = vec![0.0; labels.len()];
        let mut yaw_trace = Vec::new();
        for i in 0..n {
            let t = i as f64 * FRAME_S;
            let y0 = yaw;
            // Turning left by yaw moves world features to -az in the head.
            let outs = sim.frame(&|az, el| world(az + y0, el, t));
            for (k, v) in outs.iter().enumerate() {
                outs_sum[k] += v;
            }
            if closed {
                yaw += gain * (outs[o.steer_l] - outs[o.steer_r]) * FRAME_S;
            }
            if i % 50 == 0 {
                yaw_trace.push(json!([t * 1000.0, yaw]));
            }
        }
        let mean_out: Vec<f64> = outs_sum.iter().map(|x| x / n as f64).collect();
        let mut cells = serde_json::Map::new();
        let mut line = Vec::new();
        for (p, g) in &groups {
            if g.is_empty() {
                continue;
            }
            let r = mean(&sim.rates(g));
            let short = p
                .rsplit_once('.')
                .map(|(a, b)| format!("{}.{b}", a.rsplit('.').next().unwrap()))
                .unwrap();
            line.push(format!("{short}={r:.1}"));
            cells.insert(short, json!(r));
        }
        println!("  {name:<31} {}", line.join(" "));
        println!(
            "  {:<31} outputs steer L {:.3} R {:.3} escape {:.3} backup {:.3} approach {:.3}{}",
            "",
            mean_out[o.steer_l],
            mean_out[o.steer_r],
            mean_out[o.escape],
            mean_out[o.backup],
            mean_out[o.approach],
            if closed {
                format!("; body yaw {yaw:+.1} deg (+ = left)")
            } else {
                String::new()
            }
        );
        results.insert(
            name.into(),
            json!({"cells_mean": cells, "outputs_mean": labels.iter().cloned().zip(mean_out.iter().map(|x| json!(x))).collect::<serde_json::Map<_,_>>(),
                   "closed_loop": closed, "final_yaw_deg": yaw, "yaw_trace": yaw_trace}),
        );
    }
    Value::Object(results)
}

// ------------------------------------------------------------------ main

fn load_runner(
    frag: &Fragment,
    spec: &SnapshotSpec,
    path: &std::path::Path,
    seed: u64,
) -> Result<Runner, String> {
    snapshot::write_snapshot(frag, spec, path)?;
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    runner
        .import_network_json(&raw)
        .map_err(|e| e.to_string())?;
    fastrand::seed(seed);
    runner.set_dt(1.0);
    Ok(runner)
}

/// Resting-point calibration on the uniform background: the runtime's
/// pulse-coded sensors and depressing ribbons shift graded cells from the
/// analytic design point, so each listed type's tonic current is stepped by
/// rt(target) - rt(measured) (the analytic map as a Newton step), all types
/// together, `iters` times.
fn calibrate_rest(
    frag: &mut Fragment,
    spec: &SnapshotSpec,
    path: &std::path::Path,
    targets: &std::path::Path,
    iters: usize,
    seed: u64,
    out: &std::path::Path,
) -> Result<(), String> {
    let t: serde_json::Map<String, Value> = serde_json::from_str(
        &std::fs::read_to_string(targets).map_err(|e| format!("{}: {e}", targets.display()))?,
    )
    .map_err(|e| e.to_string())?;
    let design: HashMap<String, f64> = t
        .keys()
        .filter_map(|k| {
            let v = frag.types.get(k)?.get("tonic_current")?.as_f64()?;
            Some((k.clone(), v))
        })
        .collect();
    for it in 0..=iters {
        let runner = load_runner(frag, spec, path, seed)?;
        let mut sim = Sim::new(runner, frag);
        sim.run(400.0, &|_, _, _| BG);
        sim.reset();
        sim.run(400.0, &|_, _, _| BG);
        let mut row = Vec::new();
        for (ty, target) in &t {
            let Some(target) = target.as_f64() else {
                continue;
            };
            let cells: Vec<String> = frag
                .cells
                .iter()
                .filter(|c| &c.ty == ty)
                .map(|c| c.name.clone())
                .collect();
            if cells.is_empty() {
                continue;
            }
            let m = mean(&sim.rates(&cells));
            row.push(format!("{ty}={m:.3}"));
            if it < iters {
                let step = release_tonic(target) - release_tonic(m.clamp(0.005, 0.99));
                if let Some(bio) = frag.types.get_mut(ty) {
                    let v = bio
                        .get("tonic_current")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    bio.insert("tonic_current".into(), json!(v + 0.8 * step));
                }
            }
        }
        println!("# calibrate-rest iteration {it}: {}", row.join(" "));
    }
    let mut types = serde_json::Map::new();
    for (ty, d) in &design {
        let v = frag.types[ty]["tonic_current"].as_f64().unwrap_or(0.0);
        println!(
            "# calibrated {ty}: tonic {d:.3} -> {v:.3} (offset {:+.3})",
            v - d
        );
        types.insert(ty.clone(), json!({"tonic_current": v}));
    }
    let p = out.join("calibrated_tune.json");
    std::fs::write(
        &p,
        serde_json::to_string_pretty(&json!({"types": types})).unwrap(),
    )
    .map_err(|e| e.to_string())?;
    println!("# wrote {}", p.display());
    Ok(())
}

fn main() -> Result<(), String> {
    let mut template = PathBuf::from("network.json");
    let mut body_name = "nao".to_string();
    let mut depth = PathwayDepth::Core;
    let mut tests: Vec<String> = Vec::new();
    let mut out = PathBuf::from("target/pathway-probe");
    let mut quick = false;
    let mut seed = 7u64;
    let mut hfov: Option<(f64, f64)> = None;
    let mut cones: Option<usize> = None;
    let mut tune: Option<PathBuf> = None;
    let mut rest_targets: Option<PathBuf> = None;
    let mut calib_iters = 4usize;
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--template" => template = it.next().map(PathBuf::from).ok_or("--template PATH")?,
            "--body" => body_name = it.next().ok_or("--body nao|hexapod")?,
            "--depth" => {
                let d = it.next().ok_or("--depth NAME")?;
                depth = *PathwayDepth::ALL
                    .iter()
                    .find(|x| x.name() == d)
                    .ok_or(format!("unknown depth {d}"))?;
            }
            "--tests" => {
                tests = it
                    .next()
                    .ok_or("--tests a,b")?
                    .split(',')
                    .map(String::from)
                    .collect()
            }
            "--out" => out = it.next().map(PathBuf::from).ok_or("--out DIR")?,
            "--quick" => quick = true,
            "--seed" => seed = it.next().and_then(|x| x.parse().ok()).ok_or("--seed N")?,
            // Calibration: a narrower camera (fewer insect columns) ...
            "--hfov" => {
                let v = it.next().ok_or("--hfov H,V")?;
                let (h, w) = v.split_once(',').ok_or("--hfov H,V")?;
                hfov = Some((
                    h.parse().map_err(|_| "--hfov H,V")?,
                    w.parse().map_err(|_| "--hfov H,V")?,
                ));
            }
            // ... or fewer cones, with the tier's stages unchanged.
            "--cones" => cones = Some(it.next().and_then(|x| x.parse().ok()).ok_or("--cones N")?),
            // {"types": {type: {bio: value}}, "scale": [[pre_type|"sensor", post_type, k]]}
            "--tune" => tune = Some(it.next().map(PathBuf::from).ok_or("--tune FILE")?),
            // {type: target release}: measure each graded type's resting
            // release in the runtime and Newton-step its tonic current to
            // the design target (writes calibrated_tune.json for --tune).
            "--calibrate-rest" => {
                rest_targets = Some(
                    it.next()
                        .map(PathBuf::from)
                        .ok_or("--calibrate-rest FILE")?,
                )
            }
            "--calibrate-iters" => {
                calib_iters = it
                    .next()
                    .and_then(|x| x.parse().ok())
                    .ok_or("--calibrate-iters N")?
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let mut body = match body_name.as_str() {
        "nao" => BodySpec::nao_v6(),
        "hexapod" => BodySpec::freenove_hexapod(),
        b => return Err(format!("unknown body {b}")),
    };
    if let Some((h, v)) = hfov {
        for c in &mut body.cameras {
            c.hfov_deg = h;
            c.vfov_deg = v;
        }
    }
    if tests.is_empty() {
        tests = if body_name == "nao" {
            vec!["retina", "ds", "orientation", "sc"]
        } else {
            vec!["motion", "objects"]
        }
        .into_iter()
        .map(String::from)
        .collect();
    }
    std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let tpl: Value = serde_json::from_str(
        &std::fs::read_to_string(&template).map_err(|e| format!("{}: {e}", template.display()))?,
    )
    .map_err(|e| e.to_string())?;

    let t0 = Instant::now();
    let mut sel =
        framework::select_pathways(&body, None, depth).ok_or("no pathway for this body")?;
    // Vision only: other senses' sensors are not light.
    sel.pathways.retain(|k| *k == PathwayKind::Vision);
    let mut frag = match cones {
        Some(n) if sel.biomimicry == framework::Biomimicry::Primate => {
            let mut b = aarnn_pathways::vision::primate::budget(depth);
            b.cones = n;
            let mut f = aarnn_pathways::fragment::Fragment::new();
            f.merge(aarnn_pathways::vision::primate::build_with_budget(
                &body, depth, b,
            )?)?;
            f.validate()?;
            f
        }
        _ => framework::build(&body, &sel)?,
    };
    if let Some(p) = &tune {
        let t: Value = serde_json::from_str(
            &std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))?,
        )
        .map_err(|e| e.to_string())?;
        if let Some(types) = t.get("types").and_then(Value::as_object) {
            for (name, bio) in types {
                let ty = frag
                    .types
                    .get_mut(name)
                    .ok_or(format!("tune: unknown type {name}"))?;
                for (k, v) in bio.as_object().ok_or("tune: types.* must be objects")? {
                    ty.insert(k.clone(), v.clone());
                }
            }
        }
        for row in t
            .get("scale")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (a, b, k) = (
                row[0].as_str().unwrap_or(""),
                row[1].as_str().unwrap_or(""),
                row[2].as_f64().unwrap_or(1.0),
            );
            let n = frag.scale_weights(a, b, k);
            println!("# tune: {a} -> {b} x{k} ({n} synapses)");
        }
    }
    let outputs = snapshot::body_outputs(&body, &mut frag);
    let labels: Vec<String> = outputs.iter().map(|o| o.label.clone()).collect();
    let mut spec = SnapshotSpec::new(&body.profile, tpl, outputs);
    spec.depth = framework::runtime_depth(sel.biomimicry);
    let path = out.join(format!(
        "{}_vision_{}.network.json",
        body.profile,
        depth.name()
    ));
    if let Some(p) = &rest_targets {
        calibrate_rest(&mut frag, &spec, &path, p, calib_iters, seed, &out)?;
    }
    let (n, s, o, syn) = snapshot::write_snapshot(&frag, &spec, &path)?;
    let build_s = t0.elapsed().as_secs_f64();
    let t1 = Instant::now();
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let mut runner = Runner::new(
        LIFParams::default(),
        STDPParams::default(),
        NetworkConfig::default(),
        NeuronModel::Aarnn,
        Learning::Aarnn,
    );
    runner
        .import_network_json(&raw)
        .map_err(|e| e.to_string())?;
    drop(raw);
    fastrand::seed(seed);
    runner.set_dt(1.0);
    let import_s = t1.elapsed().as_secs_f64();
    println!(
        "# {} {:?} depth={} : {s} receptors, {n} hidden, {o} outputs, {syn} synapses; build+write {build_s:.1} s, import {import_s:.1} s; growth {}",
        body.profile,
        sel.biomimicry,
        depth.name(),
        runner.net.growth_enabled
    );
    let fovea = match body.cameras.first() {
        Some(c) => aarnn_pathways::lattice::camera_axis(c),
        None => (0.0, 0.0),
    };
    let mut sim = Sim::new(runner, &frag);
    // Settle on the background.
    sim.run(500.0, &|_, _, _| BG);
    sim.reset();
    sim.run(500.0, &|_, _, _| BG);
    let mut spont = serde_json::Map::new();
    for (stage, _) in frag.stage_counts() {
        let cells = names(&frag, &format!("{stage}."));
        let r = mean(&sim.rates(&cells));
        println!("  spontaneous {stage:<40} {r:.3}");
        spont.insert(stage, json!(r));
    }
    let mut report = json!({"body": body.profile, "depth": depth.name(), "receptors": s, "hidden": n, "outputs": o, "synapses": syn,
        "stage_counts": frag.stage_counts(), "spontaneous": spont, "build_s": build_s, "import_s": import_s});
    for t in &tests {
        println!("## {t}");
        let v = match (body_name.as_str(), t.as_str()) {
            ("nao", "retina") => retina_tests(&mut sim, &frag, fovea, quick),
            ("nao", "ds") => ds_tests(&mut sim, &frag, quick),
            ("nao", "orientation") => orientation_tests(&mut sim, &frag, fovea, quick),
            ("nao", "sc") => sc_tests(&mut sim, &body, fovea, quick),
            ("hexapod", "motion") => insect_motion_tests(&mut sim, &frag, quick),
            ("hexapod", "objects") => insect_object_tests(&mut sim, &frag, &labels, quick),
            (b, t) => return Err(format!("no test {t} for {b}")),
        };
        report[t.as_str()] = v;
    }
    let f = sim.total_frames.max(1) as f64;
    let net_ms = sim.net_ns as f64 / f / 1e6;
    let samp_us = sim.sample_ns as f64 / f / 1e3;
    println!(
        "# cost per 2 ms frame: network {net_ms:.3} ms (two step_sync, {:.2}x real time), receptor sampling+transduction {samp_us:.1} us, over {} frames",
        net_ms / 2.0,
        sim.total_frames
    );
    report["cost"] = json!({"network_ms_per_frame": net_ms, "realtime_factor": net_ms / 2.0, "sampling_us_per_frame": samp_us, "frames": sim.total_frames});
    let rp = out.join(format!("probe_{}_{}.json", body.profile, depth.name()));
    std::fs::write(&rp, serde_json::to_string_pretty(&report).unwrap())
        .map_err(|e| e.to_string())?;
    println!("# wrote {}", rp.display());
    Ok(())
}
