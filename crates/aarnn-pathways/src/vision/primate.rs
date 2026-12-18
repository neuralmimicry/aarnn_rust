// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Primate eye-to-brain pathway (NAO): retina -> LGN -> V1, and retina /
//! V1 -> superior colliculus -> brainstem gaze generator -> head.
//!
//! Retina (Masland 2012; Wässle 2004; Dacey 2000):
//! * cones (body-side sensors) report glutamate release, high in darkness;
//! * horizontal cells (H1-like, graded) pool cones widely and feed back an
//!   antagonistic surround: modelled as HC -> OFF bipolar inhibitory and
//!   HC -> ON bipolar excitatory, the net sign of cone feedback through the
//!   bipolar synapse (Thoreson & Mangel 2012);
//! * midget bipolars (one cone each in the central retina, more outside
//!   10 deg; Wässle et al. 1994) and diffuse bipolars (pooling 5-10 cones);
//!   OFF types keep the cone's sign (ionotropic), ON types invert it
//!   (mGluR6 / TRPM1: a tonically open conductance closed by glutamate);
//! * ribbon depression makes diffuse bipolars transient and midget ones
//!   sustained (Jarsky et al. 2011): set through each type's STP;
//! * narrow-field glycinergic amacrines give ON/OFF crossover inhibition,
//!   wide-field GABAergic amacrines a transient surround (Werblin 2010);
//! * starburst amacrines give direction selectivity: an ON-OFF DS ganglion
//!   cell is inhibited from the side where null-direction motion starts,
//!   delayed (Barlow & Levick 1965; Euler, Detwiler & Denk 2002; Briggman,
//!   Helmstaedter & Denk 2011); four cardinal directions (Oyster & Barlow
//!   1967);
//! * midget ganglion cells (sustained, small fields) -> LGN parvocellular;
//!   parasol cells (transient, ~3x wider; Dacey & Petersen 1992) -> LGN
//!   magnocellular and SC; DS cells -> SC.
//!
//! LGN: relay cells (thalamocortical bursting/tonic; retinogeniculate
//! "driver" synapses, ~1 RGC per relay; Usrey, Reppas & Reid 1999) and local
//! interneurons in triads (~25 % of cells; Sherman & Guillery 2006). Deeper
//! tiers add the thalamic reticular nucleus and layer-6 feedback.
//!
//! V1: retinotopy by the complex-log map (Schwartz 1977; a = 0.75 deg, Horton
//! & Hoyt 1991); an orientation-preference map with pinwheels (Bonhoeffer &
//! Grinvald 1991) built from superposed plane waves (Wolf & Geisel 1998;
//! Kaschube et al. 2010); simple cells summing ON and OFF LGN subfields side
//! by side (Hubel & Wiesel 1962; Reid & Alonso 1995; Ferster, Chung &
//! Wheat 1996) in even and odd phase; complex cells pooling simple cells of
//! one orientation across phase and position (Alonso & Martinez 1998);
//! fast-spiking basket cells for normalisation (Carandini & Heeger 2012).
//! Parvo input -> layer 4Cβ -> layers 2/3; magno -> 4Cα -> layer 5, whose
//! corticotectal cells project to the SC (Lund 1988; Fries 1984).
//!
//! The NAO's two cameras look ahead and down (not two forward eyes), so
//! there is one composite retina with its fovea on the top camera's axis and
//! no ocular-dominance structure, which needs binocular overlap. Colour:
//! cones carry their L/M/S identity in their labels; with luminance-only
//! scenes they respond alike and no colour-opponent stage is built yet.

use serde_json::{Map, Value, json};

use super::{gauss, mosaic, within};
use crate::fragment::{
    Fragment, attrs, exact, graded, release_tonic, spiking, w_drive, w_drive_hz, w_sensor,
};
use crate::framework::{BodySpec, PathwayDepth};
use crate::hubs::{self, SC_RATE_HZ, SC_SUP};
use crate::lattice::{PrimateRetinaLattice, angle_between, camera_axis, in_camera_fov};

/// Baseline cone value (events per frame) at the adapted operating point.
pub const CONE_REST: f64 = 0.25;
/// Cone -> horizontal cell drive (mV/ms at sensor value 1).
pub const HC_CONE_MV: f64 = 40.0;
/// Cone -> bipolar centre drive (mV/ms at sensor value 1).
pub const BC_CONE_MV: f64 = 60.0;
/// Horizontal cell -> bipolar surround (mV/ms at full release).
pub const BC_HC_MV: f64 = 16.0;
const AC_WIDE_MV: f64 = 6.0;
const AC_NARROW_MV: f64 = 14.0;
const SAC_BC_MV: f64 = 10.0;

struct Pop {
    names: Vec<String>,
    pts: Vec<(f64, f64)>,
    spacing: Vec<f64>,
}

impl Pop {
    fn new() -> Self {
        Self {
            names: Vec::new(),
            pts: Vec::new(),
            spacing: Vec::new(),
        }
    }
    fn len(&self) -> usize {
        self.names.len()
    }
}

fn retina_pos(az: f64, el: f64, layer: f64) -> [f64; 3] {
    [0.95 - layer, 0.003 * az, -0.1 + 0.003 * el]
}

fn lgn_pos(az: f64, el: f64, fovea: (f64, f64), layer: f64) -> [f64; 3] {
    // Each LGN maps the contralateral hemifield.
    let side = if az - fovea.0 >= 0.0 { -1.0 } else { 1.0 };
    [
        -0.1 - 0.002 * (el - fovea.1),
        side * (0.25 + 0.002 * (az - fovea.0).abs()),
        0.0 + layer,
    ]
}

/// Complex-log cortical coordinates (Schwartz 1977), a = 0.75 deg.
fn cortex_coords(az: f64, el: f64, fovea: (f64, f64)) -> (f64, f64) {
    let (x, y) = (az - fovea.0, el - fovea.1);
    let a = 0.75;
    let (re, im) = (x.abs() + a, y);
    ((re * re + im * im).sqrt().ln(), im.atan2(re))
}

fn v1_pos(az: f64, el: f64, fovea: (f64, f64), layer: f64) -> [f64; 3] {
    let (u, v) = cortex_coords(az, el, fovea);
    let side = if az - fovea.0 >= 0.0 { -1.0 } else { 1.0 };
    [
        -0.95 + 0.05 * u,
        side * (0.05 + 0.08 * (1.0 + v)),
        0.1 - layer,
    ]
}

/// Orientation preference (deg, 0..180) at a cortical position: half the
/// phase of a superposition of plane waves (pinwheels at its zeros).
fn orientation_map(u: f64, v: f64, seed: u64) -> f64 {
    let lambda = 0.55;
    let (mut re, mut im) = (0.0, 0.0);
    for j in 0..8 {
        let th = std::f64::consts::PI * j as f64 / 8.0;
        let ph = 2.0 * std::f64::consts::PI * crate::lattice::unit(seed, j as u64);
        let k = 2.0 * std::f64::consts::PI / lambda;
        let arg = k * (th.cos() * u + th.sin() * v * 0.8) + ph;
        re += arg.cos();
        im += arg.sin();
    }
    (0.5 * im.atan2(re).to_degrees()).rem_euclid(180.0)
}

/// Tonic-current corrections (mV/ms) measured in the runtime so the outer
/// retina rests near its design point on a uniform adapted background
/// (`visual_pathway_probe --calibrate-rest`, Core tier with 120 cones; after
/// three coupled iterations HC rests at 0.46, bipolars 0.33-0.43, SAC 0.58).
/// The pulse-coded cone input and the conductance-like graded membrane
/// shift the resting point from the analytic `release_tonic` value.
const REST_OFFSETS: &[(&str, f64)] = &[
    ("Retina:HC", 3.122),
    ("Retina:midget_BC_OFF", 7.065),
    ("Retina:midget_BC_ON", 5.011),
    ("Retina:diffuse_BC_OFF", 7.008),
    ("Retina:diffuse_BC_ON", 3.065),
    ("Retina:SAC_GABA", 4.477),
];

pub struct Budget {
    pub cones: usize,
    pub v1_spacing: f64,
    pub dsgc: bool,
    pub amacrine: bool,
    pub lgn: bool,
    pub v1: bool,
    pub complex: bool,
    pub feedback: bool,
}

pub fn budget(depth: PathwayDepth) -> Budget {
    match depth {
        PathwayDepth::Reflex => Budget {
            cones: 150,
            v1_spacing: 0.0,
            dsgc: false,
            amacrine: false,
            lgn: false,
            v1: false,
            complex: false,
            feedback: false,
        },
        PathwayDepth::Core => Budget {
            cones: 400,
            v1_spacing: 1.6,
            dsgc: true,
            amacrine: false,
            lgn: true,
            v1: true,
            complex: false,
            feedback: false,
        },
        PathwayDepth::Standard => Budget {
            cones: 900,
            v1_spacing: 1.3,
            dsgc: true,
            amacrine: true,
            lgn: true,
            v1: true,
            complex: true,
            feedback: false,
        },
        PathwayDepth::Detailed => Budget {
            cones: 2000,
            v1_spacing: 1.0,
            dsgc: true,
            amacrine: true,
            lgn: true,
            v1: true,
            complex: true,
            feedback: true,
        },
    }
}

/// Bounding field (az, el ranges) of a body's cameras.
pub fn camera_field(body: &BodySpec) -> ((f64, f64), (f64, f64)) {
    let (mut az0, mut az1, mut el0, mut el1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for c in &body.cameras {
        let (az, el) = camera_axis(c);
        az0 = az0.min(az - c.hfov_deg / 2.0);
        az1 = az1.max(az + c.hfov_deg / 2.0);
        el0 = el0.min(el - c.vfov_deg / 2.0);
        el1 = el1.max(el + c.vfov_deg / 2.0);
    }
    ((az0, az1), (el0, el1))
}

fn in_any(body: &BodySpec, az: f64, el: f64) -> bool {
    body.cameras.iter().any(|c| in_camera_fov(c, az, el))
}

/// Normalised Gaussian pooling: connects `pre` points within `radius` of
/// each target with weights summing to `total_w`.
fn pool(
    frag: &mut Fragment,
    pre: &Pop,
    post: &str,
    at: (f64, f64),
    sigma: f64,
    radius: f64,
    total_w: f64,
    sensor: bool,
) -> usize {
    let near = within(&pre.pts, at.0, at.1, radius);
    let gs: Vec<f64> = near.iter().map(|(_, d)| gauss(*d, sigma)).collect();
    let sum: f64 = gs.iter().sum();
    if sum <= 0.0 {
        return 0;
    }
    for ((i, _), g) in near.iter().zip(&gs) {
        let w = total_w * g / sum;
        if sensor {
            frag.sense(&pre.names[*i], post, w);
        } else {
            frag.connect(&pre.names[*i], post, w);
        }
    }
    near.len()
}

/// Builds the primate pathway for `body` at `depth`.
pub fn build(body: &BodySpec, depth: PathwayDepth) -> Result<Fragment, String> {
    build_with_budget(body, depth, budget(depth))
}

/// [`build`] with an explicit budget (e.g. fewer cones for a calibration
/// probe; the stages present still follow the budget's flags).
pub fn build_with_budget(
    body: &BodySpec,
    depth: PathwayDepth,
    b: Budget,
) -> Result<Fragment, String> {
    if body.cameras.is_empty() {
        return Err("primate vision needs a camera".into());
    }
    let gain = 1.0;
    let mut f = Fragment::new();
    let lattice = PrimateRetinaLattice::build(&body.cameras, b.cones, 11);
    let fovea = lattice.fovea;
    let s0 = lattice.s0_deg;
    let e2 = lattice.e2_deg;
    let cone_sp = |e: f64| s0 * (1.0 + e / e2);
    let keep = |az: f64, el: f64| in_any(body, az, el);

    // ---------------------------------------------------------- types
    // Graded retinal cells follow the design equations (no active-dendrite
    // gain or adaptive threshold); ribbon depression is set per type.
    // Resting points: cones at CONE_REST, horizontal cells at half release.
    let rt = release_tonic;
    let ribbon = |mut m: Map<String, Value>, u: f64, rec: f64| {
        m = exact(m);
        m.insert("stp_enabled".into(), json!(true));
        m.insert("stp_u".into(), json!(u));
        m.insert("stp_tau_rec_ms".into(), json!(rec));
        m.insert("stp_tau_facil_ms".into(), json!(5.0));
        m
    };
    f.ty(
        "Retina:HC",
        exact(graded(40.0, 20.0, rt(0.5) - HC_CONE_MV * CONE_REST)),
    );
    // OFF bipolars keep the cone's sign; ON bipolars (TRPM1 open at rest,
    // closed by glutamate through mGluR6) invert it. Each rests at half
    // release with the horizontal-cell surround at half release.
    let off_tonic = rt(0.5) - BC_CONE_MV * CONE_REST + 0.5 * BC_HC_MV;
    let on_tonic = rt(0.5) + BC_CONE_MV * CONE_REST - 0.5 * BC_HC_MV;
    f.ty(
        "Retina:midget_BC_OFF",
        ribbon(graded(20.0, 20.0, off_tonic), 0.1, 200.0),
    );
    f.ty(
        "Retina:midget_BC_ON",
        ribbon(graded(20.0, 20.0, on_tonic), 0.1, 200.0),
    );
    f.ty(
        "Retina:diffuse_BC_OFF",
        ribbon(graded(15.0, 20.0, off_tonic), 0.5, 300.0),
    );
    f.ty(
        "Retina:diffuse_BC_ON",
        ribbon(graded(15.0, 20.0, on_tonic), 0.5, 300.0),
    );
    f.ty(
        "Retina:AC_narrow_glycine",
        exact(graded(20.0, 20.0, rt(0.5) - 0.5 * AC_NARROW_MV)),
    );
    f.ty(
        "Retina:AC_wide_GABA",
        exact(graded(60.0, 20.0, rt(0.5) - 0.5 * 2.0 * AC_WIDE_MV)),
    );
    f.ty(
        "Retina:SAC_GABA",
        exact(graded(40.0, 20.0, rt(0.3) - 0.5 * 2.0 * SAC_BC_MV)),
    );
    f.ty("Retina:RGC_midget", spiking("RS", 0.0));
    f.ty("Retina:RGC_parasol", spiking("RS", 0.0));
    f.ty("Retina:RGC_DS", spiking("RS", 0.0));
    for (ty, off) in REST_OFFSETS {
        if let Some(bio) = f.types.get_mut(*ty) {
            let v = bio
                .get("tonic_current")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            bio.insert("tonic_current".into(), json!(v + off));
        }
    }

    // ---------------------------------------------------------- cones
    let mut cones = Pop::new();
    for r in &lattice.receptors {
        let label = f.sensor(
            format!("{}.{}.{:04}", r.camera, r.cone.tag(), r.id),
            "vision",
            "photoreceptor",
            json!({"receptor": r.cone.tag(), "camera": r.camera, "az_deg": r.az_deg, "el_deg": r.el_deg,
                   "aperture_fwhm_deg": r.spacing_deg, "polarity": "dark_high", "model": "cone"}),
        );
        cones.names.push(label);
        cones.pts.push((r.az_deg, r.el_deg));
        cones.spacing.push(r.spacing_deg);
    }

    // ---------------------------------------------------------- horizontal cells
    let mut hc = Pop::new();
    for (i, (az, el, _, sp)) in mosaic(fovea, |e| 2.5 * cone_sp(e), 90.0, keep)
        .into_iter()
        .enumerate()
    {
        let n = f.cell(
            format!("vis.retina.HC.{i:04}"),
            "Retina:HC",
            "retina",
            retina_pos(az, el, 0.01),
            attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
        );
        pool(
            &mut f,
            &cones,
            &n,
            (az, el),
            1.0 * sp,
            2.0 * sp,
            w_sensor(HC_CONE_MV, gain),
            true,
        );
        hc.names.push(n);
        hc.pts.push((az, el));
        hc.spacing.push(sp);
    }
    for i in 0..hc.len() {
        for (j, _) in within(&hc.pts, hc.pts[i].0, hc.pts[i].1, 1.6 * hc.spacing[i]) {
            if j > i {
                let (a, c) = (hc.names[i].clone(), hc.names[j].clone());
                f.gap(&a, &c, 0.05);
            }
        }
    }

    // ---------------------------------------------------------- bipolars
    let bipolar = |f: &mut Fragment,
                   kind: &str,
                   mult: &dyn Fn(f64) -> f64,
                   centre_sigma: f64|
     -> (Pop, Pop) {
        let mut on = Pop::new();
        let mut off = Pop::new();
        for (i, (az, el, _, sp)) in mosaic(fovea, |e| mult(e) * cone_sp(e), 90.0, keep)
            .into_iter()
            .enumerate()
        {
            for (pol, pop) in [("OFF", &mut off), ("ON", &mut on)] {
                let ty = format!("Retina:{kind}_BC_{pol}");
                let n = f.cell(
                    format!("vis.retina.{kind}_BC_{pol}.{i:04}"),
                    &ty,
                    "retina",
                    retina_pos(az, el, 0.02),
                    attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
                );
                // Centre: the cone's glutamate. OFF keeps its sign, ON inverts it.
                let sign = if pol == "OFF" { 1.0 } else { -1.0 };
                pool(
                    f,
                    &cones,
                    &n,
                    (az, el),
                    centre_sigma * sp,
                    1.5 * centre_sigma * sp + 0.5 * sp,
                    w_sensor(sign * BC_CONE_MV, gain),
                    true,
                );
                // Surround: horizontal-cell feedback (net sign opposite to the centre).
                pool(
                    f,
                    &hc,
                    &n,
                    (az, el),
                    2.5 * sp,
                    5.0 * sp,
                    w_drive(-sign * BC_HC_MV, gain),
                    false,
                );
                pop.names.push(n);
                pop.pts.push((az, el));
                pop.spacing.push(sp);
            }
        }
        (on, off)
    };
    // Midget: 1 cone each inside 10 deg, converging further out.
    let midget_mult = |e: f64| (e / 10.0).max(1.0).sqrt();
    let (mbc_on, mbc_off) = bipolar(&mut f, "midget", &midget_mult, 0.5);
    let (dbc_on, dbc_off) = bipolar(&mut f, "diffuse", &|_e: f64| 2.0, 0.9);

    // ---------------------------------------------------------- amacrines
    let mut ac_wide = Pop::new();
    if b.amacrine {
        for (i, (az, el, _, sp)) in mosaic(fovea, |e| 5.0 * cone_sp(e), 90.0, keep)
            .into_iter()
            .enumerate()
        {
            let n = f.cell(
                format!("vis.retina.AC_wide.{i:04}"),
                "Retina:AC_wide_GABA",
                "retina",
                retina_pos(az, el, 0.03),
                attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
            );
            pool(
                &mut f,
                &dbc_on,
                &n,
                (az, el),
                1.0 * sp,
                1.6 * sp,
                w_drive(AC_WIDE_MV, gain),
                false,
            );
            pool(
                &mut f,
                &dbc_off,
                &n,
                (az, el),
                1.0 * sp,
                1.6 * sp,
                w_drive(AC_WIDE_MV, gain),
                false,
            );
            ac_wide.names.push(n);
            ac_wide.pts.push((az, el));
            ac_wide.spacing.push(sp);
        }
    }
    // Narrow-field crossover: ON bipolar -> AC -> OFF ganglion cells and back.
    let mut ac_from_on = Pop::new();
    let mut ac_from_off = Pop::new();
    if b.amacrine {
        for i in 0..dbc_on.len() {
            let (az, el) = dbc_on.pts[i];
            for (pol, src, dst) in [
                ("ON", &dbc_on, &mut ac_from_on),
                ("OFF", &dbc_off, &mut ac_from_off),
            ] {
                let n = f.cell(
                    format!("vis.retina.AC_narrow_{pol}.{i:04}"),
                    "Retina:AC_narrow_glycine",
                    "retina",
                    retina_pos(az, el, 0.035),
                    attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
                );
                f.connect(&src.names[i], &n, w_drive(AC_NARROW_MV, gain));
                dst.names.push(n);
                dst.pts.push((az, el));
                dst.spacing.push(dbc_on.spacing[i]);
            }
        }
    }

    // ---------------------------------------------------------- ganglion cells
    let mut mgc_on = Pop::new();
    let mut mgc_off = Pop::new();
    for (pol, src, dst) in [
        ("ON", &mbc_on, &mut mgc_on),
        ("OFF", &mbc_off, &mut mgc_off),
    ] {
        for i in 0..src.len() {
            let (az, el) = src.pts[i];
            let sp = src.spacing[i];
            let n = f.cell(
                format!("vis.retina.RGC_midget_{pol}.{i:04}"),
                "Retina:RGC_midget",
                "retina",
                retina_pos(az, el, 0.04),
                attrs(&[
                    ("az_deg", json!(az)),
                    ("el_deg", json!(el)),
                    ("polarity", json!(pol)),
                ]),
            );
            pool(
                &mut f,
                src,
                &n,
                (az, el),
                0.4 * sp,
                0.6 * sp,
                w_drive(15.0, gain),
                false,
            );
            dst.names.push(n);
            dst.pts.push((az, el));
            dst.spacing.push(sp);
        }
    }
    let mut pgc_on = Pop::new();
    let mut pgc_off = Pop::new();
    let parasol = mosaic(fovea, |e| 3.5 * cone_sp(e), 90.0, keep);
    for (i, (az, el, _, sp)) in parasol.iter().copied().enumerate() {
        for (pol, src, cross, dst) in [
            ("ON", &dbc_on, &ac_from_off, &mut pgc_on),
            ("OFF", &dbc_off, &ac_from_on, &mut pgc_off),
        ] {
            let n = f.cell(
                format!("vis.retina.RGC_parasol_{pol}.{i:04}"),
                "Retina:RGC_parasol",
                "retina",
                retina_pos(az, el, 0.045),
                attrs(&[
                    ("az_deg", json!(az)),
                    ("el_deg", json!(el)),
                    ("polarity", json!(pol)),
                ]),
            );
            pool(
                &mut f,
                src,
                &n,
                (az, el),
                0.6 * sp,
                1.2 * sp,
                w_drive(18.0, gain),
                false,
            );
            if b.amacrine {
                pool(
                    &mut f,
                    &ac_wide,
                    &n,
                    (az, el),
                    1.2 * sp,
                    2.0 * sp,
                    w_drive(-6.0, gain),
                    false,
                );
                pool(
                    &mut f,
                    cross,
                    &n,
                    (az, el),
                    0.6 * sp,
                    1.2 * sp,
                    w_drive(-5.0, gain),
                    false,
                );
            }
            dst.names.push(n);
            dst.pts.push((az, el));
            dst.spacing.push(sp);
        }
    }
    if b.amacrine {
        for (cross, dst) in [(&ac_from_off, &mgc_on), (&ac_from_on, &mgc_off)] {
            for i in 0..dst.len() {
                let (az, el) = dst.pts[i];
                let sp = dst.spacing[i];
                let n = dst.names[i].clone();
                pool(
                    &mut f,
                    cross,
                    &n,
                    (az, el),
                    0.8 * sp,
                    1.5 * sp,
                    w_drive(-4.0, gain),
                    false,
                );
            }
        }
    }

    // Direction selectivity: starburst sector + ON-OFF DS ganglion cell.
    let mut dsgc: Vec<(String, f64, f64, usize)> = Vec::new();
    if b.dsgc {
        let dirs = [
            ("left", (1.0, 0.0)),
            ("right", (-1.0, 0.0)),
            ("up", (0.0, 1.0)),
            ("down", (0.0, -1.0)),
        ];
        for (i, (az, el, _, sp)) in mosaic(fovea, |e| 4.0 * cone_sp(e), 90.0, keep)
            .into_iter()
            .enumerate()
        {
            for (k, (d, (dx, dy))) in dirs.iter().enumerate() {
                let a = attrs(&[
                    ("az_deg", json!(az)),
                    ("el_deg", json!(el)),
                    ("preferred", json!(d)),
                ]);
                let sac = f.cell(
                    format!("vis.retina.SAC_{d}.{i:04}"),
                    "Retina:SAC_GABA",
                    "retina",
                    retina_pos(az, el, 0.033),
                    a.clone(),
                );
                let g = f.cell(
                    format!("vis.retina.RGC_DS_{d}.{i:04}"),
                    "Retina:RGC_DS",
                    "retina",
                    retina_pos(az, el, 0.046),
                    a,
                );
                // Null-side subunit: displaced along the preferred direction.
                let off = 0.6 * sp;
                let at = (az + dx * off, el + dy * off);
                pool(
                    &mut f,
                    &dbc_on,
                    &sac,
                    at,
                    0.35 * sp,
                    0.7 * sp,
                    w_drive(SAC_BC_MV, gain),
                    false,
                );
                pool(
                    &mut f,
                    &dbc_off,
                    &sac,
                    at,
                    0.35 * sp,
                    0.7 * sp,
                    w_drive(SAC_BC_MV, gain),
                    false,
                );
                pool(
                    &mut f,
                    &dbc_on,
                    &g,
                    (az, el),
                    0.4 * sp,
                    0.8 * sp,
                    w_drive(10.0, gain),
                    false,
                );
                pool(
                    &mut f,
                    &dbc_off,
                    &g,
                    (az, el),
                    0.4 * sp,
                    0.8 * sp,
                    w_drive(10.0, gain),
                    false,
                );
                f.connect(&sac, &g, w_drive(-22.0, gain));
                dsgc.push((g, az, el, k));
            }
        }
    }

    // ---------------------------------------------------------- LGN
    let mut lgn_parvo: Vec<(Pop, &'static str)> = Vec::new();
    let mut lgn_magno: Vec<(Pop, &'static str)> = Vec::new();
    if b.lgn {
        f.ty("LGN:relay", spiking("TC", 0.0));
        f.ty("LGN:interneuron_GABA", spiking("LTS", 0.0));
        let mut relays: Vec<(String, f64, f64)> = Vec::new();
        for (stream, src_on, src_off, out) in [
            ("parvo", &mgc_on, &mgc_off, &mut lgn_parvo),
            ("magno", &pgc_on, &pgc_off, &mut lgn_magno),
        ] {
            for (pol, src) in [("ON", src_on), ("OFF", src_off)] {
                let mut p = Pop::new();
                for i in 0..src.len() {
                    let (az, el) = src.pts[i];
                    let layer = if stream == "magno" { 0.0 } else { 0.03 };
                    let n = f.cell(
                        format!("vis.lgn.{stream}_{pol}.{i:04}"),
                        "LGN:relay",
                        "lgn",
                        lgn_pos(az, el, fovea, layer),
                        attrs(&[
                            ("az_deg", json!(az)),
                            ("el_deg", json!(el)),
                            ("polarity", json!(pol)),
                        ]),
                    );
                    // Retinogeniculate driver synapse.
                    f.connect(&src.names[i], &n, w_drive_hz(16.0, gain, SC_RATE_HZ));
                    relays.push((n.clone(), az, el));
                    p.names.push(n);
                    p.pts.push((az, el));
                    p.spacing.push(src.spacing[i]);
                }
                out.push((p, if pol == "ON" { "ON" } else { "OFF" }));
            }
        }
        if b.amacrine {
            // Triadic local interneurons, one per ~4 relays.
            let pts: Vec<(f64, f64)> = relays.iter().map(|r| (r.1, r.2)).collect();
            for (k, idx) in (0..relays.len()).step_by(4).enumerate() {
                let (_, az, el) = relays[idx].clone();
                let n = f.cell(
                    format!("vis.lgn.interneuron.{k:04}"),
                    "LGN:interneuron_GABA",
                    "lgn",
                    lgn_pos(az, el, fovea, 0.05),
                    attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
                );
                let sp = cone_sp(angle_between((az, el), fovea)) * 3.0;
                for (j, d) in within(&pts, az, el, 1.5 * sp) {
                    let g = gauss(d, sp);
                    f.connect(&relays[j].0, &n, w_drive_hz(4.0 * g, gain, SC_RATE_HZ));
                    f.connect(&n, &relays[j].0, w_drive_hz(-3.0 * g, gain, SC_RATE_HZ));
                }
            }
        }
    }

    // ---------------------------------------------------------- V1
    let mut l5: Vec<(String, f64, f64)> = Vec::new();
    let mut v1_counts = Map::new();
    if b.v1 {
        f.ty("V1:L4_simple", spiking("RS", 0.0));
        f.ty("V1:L23_complex", spiking("RS", 0.0));
        f.ty("V1:L5_corticotectal", spiking("IB", 0.0));
        f.ty("V1:PV_basket_GABA", spiking("FS", 0.0));
        for (stream, layer_name, lgn, mult) in [
            ("parvo", "L4Cb", &lgn_parvo, b.v1_spacing),
            ("magno", "L4Ca", &lgn_magno, b.v1_spacing * 3.5),
        ] {
            let (on, off) = (&lgn[0].0, &lgn[1].0);
            let sites = mosaic(
                fovea,
                |e| {
                    mult * cone_sp(e)
                        * if stream == "parvo" {
                            midget_mult(e)
                        } else {
                            1.0
                        }
                },
                90.0,
                keep,
            );
            let mut simple: Vec<(String, f64, f64, f64, f64)> = Vec::new();
            for (i, (az, el, _, sp)) in sites.iter().copied().enumerate() {
                let (u, v) = cortex_coords(az, el, fovea);
                let theta = orientation_map(u, v, if stream == "parvo" { 5 } else { 6 });
                // Spatial period ~2.5 LGN spacings: ON and OFF subfields
                // side by side, one LGN spacing wide each.
                let lgn_sp = sp / mult.max(1e-6) * if stream == "parvo" { 1.0 } else { 3.5 };
                let lambda = 2.5 * lgn_sp;
                let sigma = 0.55 * lambda;
                let across = (theta + 90.0).to_radians();
                for (ph_name, phase) in [("even", 0.0f64), ("odd", std::f64::consts::FRAC_PI_2)] {
                    let n = f.cell(
                        format!("vis.v1.{layer_name}_simple_{ph_name}.{i:04}"),
                        "V1:L4_simple",
                        "v1",
                        v1_pos(az, el, fovea, 0.04),
                        attrs(&[
                            ("az_deg", json!(az)),
                            ("el_deg", json!(el)),
                            ("orientation_deg", json!(theta)),
                            ("phase", json!(ph_name)),
                            ("stream", json!(stream)),
                            ("lambda_deg", json!(lambda)),
                        ]),
                    );
                    let mut ws: Vec<(String, f64)> = Vec::new();
                    for (pop, sign) in [(on, 1.0), (off, -1.0)] {
                        for (j, d) in within(&pop.pts, az, el, 2.0 * sigma) {
                            let (dx, dy) = (pop.pts[j].0 - az, pop.pts[j].1 - el);
                            let x = dx * across.cos() + dy * across.sin();
                            let g = gauss(d, sigma)
                                * (2.0 * std::f64::consts::PI * x / lambda + phase).cos()
                                * sign;
                            if g > 0.05 {
                                ws.push((pop.names[j].clone(), g));
                            }
                        }
                    }
                    let sum: f64 = ws.iter().map(|x| x.1).sum();
                    for (pre, g) in ws {
                        f.connect(
                            &pre,
                            &n,
                            w_drive_hz(14.0 * g / sum.max(1e-9), gain, SC_RATE_HZ),
                        );
                    }
                    simple.push((n, az, el, theta, sp));
                }
            }
            v1_counts.insert(format!("{layer_name}_simple"), json!(simple.len()));
            // Basket cells: untuned pooling and local normalisation.
            let pts: Vec<(f64, f64)> = simple.iter().map(|s| (s.1, s.2)).collect();
            for (k, idx) in (0..simple.len()).step_by(8).enumerate() {
                let (_, az, el, _, sp) = simple[idx].clone();
                let n = f.cell(
                    format!("vis.v1.{layer_name}_PV.{k:04}"),
                    "V1:PV_basket_GABA",
                    "v1",
                    v1_pos(az, el, fovea, 0.05),
                    attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
                );
                for (j, d) in within(&pts, az, el, 2.0 * sp) {
                    let g = gauss(d, sp);
                    f.connect(&simple[j].0, &n, w_drive_hz(3.0 * g, gain, SC_RATE_HZ));
                    f.connect(&n, &simple[j].0, w_drive_hz(-3.0 * g, gain, SC_RATE_HZ));
                }
            }
            if b.complex {
                let (ty, layer, out_layer) = if stream == "parvo" {
                    ("V1:L23_complex", "L23", 0.0)
                } else {
                    ("V1:L5_corticotectal", "L5", 0.08)
                };
                let mut n_complex = 0;
                for (i, (az, el, _, sp)) in sites.iter().copied().enumerate() {
                    let theta = simple[2 * i].3;
                    let n = f.cell(
                        format!("vis.v1.{layer}_complex.{i:04}"),
                        ty,
                        "v1",
                        v1_pos(az, el, fovea, out_layer),
                        attrs(&[
                            ("az_deg", json!(az)),
                            ("el_deg", json!(el)),
                            ("orientation_deg", json!(theta)),
                        ]),
                    );
                    let mut ws = Vec::new();
                    for (j, d) in within(&pts, az, el, 1.6 * sp) {
                        let dth = ((simple[j].3 - theta + 90.0).rem_euclid(180.0) - 90.0).abs();
                        if dth < 22.5 {
                            ws.push((simple[j].0.clone(), gauss(d, sp)));
                        }
                    }
                    let sum: f64 = ws.iter().map(|x| x.1).sum();
                    for (pre, g) in ws {
                        f.connect(
                            &pre,
                            &n,
                            w_drive_hz(12.0 * g / sum.max(1e-9), gain, SC_RATE_HZ),
                        );
                    }
                    if stream == "magno" {
                        l5.push((n.clone(), az, el));
                    }
                    n_complex += 1;
                }
                v1_counts.insert(format!("{layer}_complex"), json!(n_complex));
            }
        }
        if b.feedback {
            // Layer-6 corticothalamic feedback and the reticular nucleus.
            f.ty("V1:L6_corticothalamic", spiking("RS", 0.0));
            f.ty("TRN:reticular_GABA", spiking("LTS", 0.0));
            let relays: Vec<(String, (f64, f64))> = lgn_parvo
                .iter()
                .chain(lgn_magno.iter())
                .flat_map(|(p, _)| {
                    p.names
                        .iter()
                        .cloned()
                        .zip(p.pts.iter().copied())
                        .collect::<Vec<_>>()
                })
                .collect();
            let pts: Vec<(f64, f64)> = relays.iter().map(|r| r.1).collect();
            for (k, idx) in (0..relays.len()).step_by(6).enumerate() {
                let (az, el) = relays[idx].1;
                let sp = cone_sp(angle_between((az, el), fovea)) * 3.0;
                let l6 = f.cell(
                    format!("vis.v1.L6_corticothalamic.{k:04}"),
                    "V1:L6_corticothalamic",
                    "v1",
                    v1_pos(az, el, fovea, 0.1),
                    attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
                );
                let trn = f.cell(
                    format!("vis.trn.reticular.{k:04}"),
                    "TRN:reticular_GABA",
                    "trn",
                    lgn_pos(az, el, fovea, 0.08),
                    attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
                );
                for (j, d) in within(&pts, az, el, 1.5 * sp) {
                    let g = gauss(d, sp);
                    f.connect(&relays[j].0, &l6, w_drive_hz(2.0 * g, gain, SC_RATE_HZ));
                    f.connect(&relays[j].0, &trn, w_drive_hz(3.0 * g, gain, SC_RATE_HZ));
                    f.connect(&l6, &relays[j].0, w_drive_hz(1.5 * g, gain, SC_RATE_HZ));
                    f.connect(&trn, &relays[j].0, w_drive_hz(-3.0 * g, gain, SC_RATE_HZ));
                }
                f.connect(&l6, &trn, w_drive_hz(3.0, gain, SC_RATE_HZ));
            }
        }
    }

    // ---------------------------------------------------------- SC
    let joint_span = [239.0, 68.0];
    let field = camera_field(body);
    let sc = hubs::primate_sc(
        &mut f,
        field,
        fovea,
        &body.gaze_outputs,
        joint_span,
        40.0,
        depth,
    );
    // Retinotectal: transient (parasol-class) and DS ganglion cells.
    let tect: Vec<(String, f64, f64)> = pgc_on
        .names
        .iter()
        .zip(&pgc_on.pts)
        .chain(pgc_off.names.iter().zip(&pgc_off.pts))
        .map(|(n, p)| (n.clone(), p.0, p.1))
        .collect();
    hubs::project_to_sc(&mut f, &tect, SC_SUP, 3.0, 5.0, SC_RATE_HZ);
    let ds: Vec<(String, f64, f64)> = dsgc.iter().map(|d| (d.0.clone(), d.1, d.2)).collect();
    hubs::project_to_sc(&mut f, &ds, SC_SUP, 3.0, 3.0, SC_RATE_HZ);
    hubs::project_to_sc(&mut f, &l5, SC_SUP, 3.0, 5.0, SC_RATE_HZ);

    let mut meta = Map::new();
    meta.insert("cones".into(), json!(cones.len()));
    meta.insert("cone_s0_deg".into(), json!(s0));
    meta.insert("fovea".into(), json!([fovea.0, fovea.1]));
    meta.insert("v1".into(), Value::Object(v1_counts));
    meta.insert("depth".into(), json!(depth.name()));
    meta.insert("sc_integrators".into(), json!(sc.integrator[0].len()));
    f.meta.insert("vision_primate".into(), Value::Object(meta));
    f.validate()?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_nao_pathway_has_every_stage() {
        let f = build(&BodySpec::nao_v6(), PathwayDepth::Standard).unwrap();
        let c = f.stage_counts();
        for stage in [
            "vis.retina.HC",
            "vis.retina.midget_BC_ON",
            "vis.retina.diffuse_BC_OFF",
            "vis.retina.RGC_midget_ON",
            "vis.retina.RGC_parasol_OFF",
            "vis.retina.RGC_DS_left",
            "vis.retina.SAC_up",
            "vis.lgn.parvo_ON",
            "vis.lgn.magno_OFF",
            "vis.lgn.interneuron",
            "vis.v1.L4Cb_simple_even",
            "vis.v1.L23_complex",
            "vis.v1.L5_complex",
            "vis.sc_sup.vis",
            "sc.sc_deep.burst",
            "sc.brainstem.opn",
        ] {
            assert!(
                c.get(stage).copied().unwrap_or(0) > 0,
                "missing {stage}: {c:?}"
            );
        }
        assert!(f.sensors.len() > 800);
        assert!(f.cells.len() < 12_000, "{}", f.cells.len());
        // ON bipolars invert the cone's sign; OFF keep it.
        let on = f
            .cells_with_prefix("vis.retina.midget_BC_ON")
            .next()
            .unwrap()
            .name
            .clone();
        assert!(f.sense_edges().filter(|e| e.1 == on).all(|e| e.2 < 0.0));
        let off = f
            .cells_with_prefix("vis.retina.midget_BC_OFF")
            .next()
            .unwrap()
            .name
            .clone();
        assert!(f.sense_edges().filter(|e| e.1 == off).all(|e| e.2 > 0.0));
        // Deeper tiers instantiate more cells.
        let core = build(&BodySpec::nao_v6(), PathwayDepth::Core).unwrap();
        assert!(core.cells.len() < f.cells.len());
        let reflex = build(&BodySpec::nao_v6(), PathwayDepth::Reflex).unwrap();
        assert!(reflex.cells.len() < core.cells.len());
        assert!(!reflex.stage_counts().contains_key("vis.lgn.parvo_ON"));
    }

    #[test]
    fn orientation_map_covers_all_orientations() {
        let mut bins = [0usize; 8];
        for i in 0..40 {
            for j in 0..40 {
                let th = orientation_map(i as f64 * 0.1, j as f64 * 0.1 - 2.0, 5);
                bins[(th / 22.5) as usize % 8] += 1;
            }
        }
        assert!(bins.iter().all(|b| *b > 60), "{bins:?}");
    }
}
