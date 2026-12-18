// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Insect eye-to-brain pathway (hexapod): compound-eye sampling -> lamina ->
//! medulla -> lobula / lobula plate -> visual projection neurons ->
//! descending neurons.
//!
//! Sampling: a hexagonal ommatidial lattice over the head camera in the
//! shared `aarnn-ommatidia-lattice-v1` format (with the fly agent), split
//! into a left and a right eye at the midline. One R1-6 sensor per column:
//! the six outer photoreceptors of neighbouring ommatidia that look the same
//! way converge on one lamina cartridge (neural superposition; Kirschfeld
//! 1967), so a column has one achromatic R1-6 signal. R7/R8 (colour, UV,
//! polarisation) are marked in the lattice (pale/yellow) but not wired: the
//! scenes are luminance-only.
//!
//! Lamina: L1, L2, L3 are inverted by R1-6's histamine (HisCl1 chloride
//! channels; Hardie 1989), so they hyperpolarise to light. L2 is transient
//! (Laughlin & Hardie 1978), L3 sustained (Silies et al. 2013).
//!
//! Medulla, ON pathway: L1 inhibits Mi1, Tm3 and Mi4 through glutamate-gated
//! chloride channels (GluClα; Molina-Obando et al. 2019), so they depolarise
//! to light. OFF pathway: L2 excites Tm1 and Tm2, L3 excites Tm9 and Mi9
//! (cholinergic), so they depolarise to dark. Mi1, Tm3, Tm1, Tm2 are fast;
//! Mi4, Mi9 and Tm9 slow (Behnia et al. 2014; Arenz et al. 2017).
//!
//! Direction selectivity: each T4 (ON) and T5 (OFF) cell of the four
//! subtypes a (front-to-back), b (back-to-front), c (up), d (down) (Maisak
//! et al. 2013) combines a fast centre with slow flanks on its dendrite
//! (Takemura et al. 2017; Shinomiya et al. 2019):
//! * T4: Mi1 + Tm3 centre; Mi9 (glutamatergic, inhibitory) on the side where
//!   preferred-direction motion starts, whose release falls for ON stimuli:
//!   delayed disinhibition, preferred-direction enhancement; Mi4 (GABA) on
//!   the far side: delayed inhibition, null-direction suppression (Haag et
//!   al. 2016; Strother et al. 2017; Groschner et al. 2022).
//! * T5: Tm1 + Tm2 centre; Tm9 (excitatory) on the leading side, CT1 (GABA)
//!   compartments on the far side (Serbe et al. 2016; Shinomiya et al. 2019).
//! The cells' thresholds make the sums supra-linear.
//!
//! Lobula plate: T4/T5 of each subtype fill one layer; the tangential cells
//! integrate them: HS cells horizontal front-to-back, VS cells downward, each
//! with motion-opponent inhibition from the neighbouring layer through
//! glutamatergic LPi interneurons (Mauss et al. 2015).
//!
//! Visual projection neurons:
//! * LPLC2: one arm in each lobula-plate layer, excited by motion radially
//!   outward from its centre: a looming detector (Klapoetke et al. 2017);
//!   LC4 tracks the angular speed of dark expanding edges (von Reyn et al.
//!   2017). Both drive the giant fibre (DNp01) for escape.
//! * LC10a / LC11: small-object cells, suppressed by wide-field motion
//!   (Keleş & Frye 2017; Ribeiro et al. 2018).
//!
//! Descending neurons (hubs `insect.*`, shared with the sonar and hearing
//! pathways): HS -> ipsilateral DNa02 (optomotor following; Rayshubskiy et
//! al. 2020, DNa02 drives ipsilateral turning); LC10 -> ipsilateral DNa02
//! and DNp09 (turning towards and approaching small objects; Bidaye et al.
//! 2020); LPLC2 -> contralateral DNa02 (turning away from a looming object)
//! and the giant fibre (von Reyn et al. 2014), which drives MDN backing
//! (Bidaye et al. 2014).

use serde_json::{Map, Value, json};

use super::{gauss, within};
use crate::fragment::{
    Fragment, attrs, exact, graded, release_tonic, spiking, w_drive, w_drive_hz, w_sensor,
};
use crate::framework::{BodySpec, PathwayDepth};
use crate::hubs::{self, InsectCentre};
use crate::lattice::OmmatidiaLattice;

/// Resting R1-6 sensor value (half the adapted range).
pub const R_REST: f64 = 0.25;
/// R1-6 -> lamina monopolar (mV/ms at sensor value 1, inhibitory).
pub const LAM_R_MV: f64 = 60.0;
/// Lamina -> medulla (mV/ms at full release).
pub const MED_LAM_MV: f64 = 16.0;
/// Spike rate at which projection weights are calibrated.
pub const PN_RATE_HZ: f64 = 60.0;
/// Preferred-direction T4/T5 rate the lobula projection neurons' inputs are
/// calibrated at (T4/T5 fire sparsely: ~5-20 Hz to gratings and edges).
pub const T4T5_RATE_HZ: f64 = 20.0;

// T4/T5 drive (mV/ms at full release) and resting drive. T4 and T5 sit
// below threshold at rest (T4 2 mV/ms under, T5 4 under; Izhikevich RS
// rheobase 4) so that only coincident or unvetoed input fires them, as in
// the fly where both are nearly silent without motion. Tuned in the
// runtime with visual_pathway_probe (square gratings, 20 deg at 2 Hz):
// at Core T4 DSI 0.24-0.37, T5 0.5-1.0, HS 0.44, VS 0.46.
const T4_MI1: f64 = 21.0;
const T4_MI4: f64 = 21.0;
const T4_TM3: f64 = 6.0;
const T4_MI9: f64 = 8.0;
const T4_REST: f64 = -2.0;
const T5_TM1: f64 = 14.0;
const T5_TM9: f64 = 10.0;
const T5_TM2: f64 = 6.0;
const T5_CT1: f64 = 10.0;
const T5_REST: f64 = -4.0;

/// Tonic-current corrections (mV/ms) measured in the runtime so each graded
/// type rests at its design release on a uniform adapted background
/// (`visual_pathway_probe --calibrate-rest`, Core tier). The pulse-coded
/// receptor input and the conductance-like graded membrane shift the
/// resting point from the analytic `release_tonic` value; L3 (tau 20 ms)
/// is the most affected and still rests near 0.4, which Tm9's correction
/// absorbs.
const REST_OFFSETS: &[(&str, f64)] = &[
    ("Lamina:L1", -0.645),
    ("Lamina:L2", -0.645),
    ("Lamina:L3", 6.835),
    ("Medulla:Mi1", -0.223),
    ("Medulla:Mi4_GABA", -0.140),
    ("Medulla:Tm1", 1.540),
    ("Medulla:Tm9", 2.882),
];

/// Directions of the four T4/T5 subtypes: a front-to-back, b back-to-front,
/// c upward, d downward, as (az, el) unit vectors for an eye on side
/// `sign` (+1 left, -1 right; az is positive to the left).
pub fn direction(sub: char, sign: f64) -> (f64, f64) {
    match sub {
        'a' => (sign, 0.0),
        'b' => (-sign, 0.0),
        'c' => (0.0, 1.0),
        _ => (0.0, -1.0),
    }
}

fn opposite(sub: char) -> char {
    match sub {
        'a' => 'b',
        'b' => 'a',
        'c' => 'd',
        _ => 'c',
    }
}

pub struct Tier {
    pub dphi_deg: f64,
    pub subtypes: &'static [char],
    pub l3: bool,
    pub vertical: bool,
    pub lplc2: bool,
    pub lc10: bool,
    pub standard: bool,
    pub feedback: bool,
}

pub fn tier(depth: PathwayDepth) -> Tier {
    let all: &'static [char] = &['a', 'b', 'c', 'd'];
    match depth {
        PathwayDepth::Reflex => Tier {
            dphi_deg: 8.0,
            subtypes: &['a', 'b'],
            l3: false,
            vertical: false,
            lplc2: false,
            lc10: false,
            standard: false,
            feedback: false,
        },
        PathwayDepth::Core => Tier {
            dphi_deg: 6.0,
            subtypes: all,
            l3: true,
            vertical: true,
            lplc2: true,
            lc10: true,
            standard: false,
            feedback: false,
        },
        PathwayDepth::Standard => Tier {
            dphi_deg: 4.5,
            subtypes: all,
            l3: true,
            vertical: true,
            lplc2: true,
            lc10: true,
            standard: true,
            feedback: false,
        },
        PathwayDepth::Detailed => Tier {
            dphi_deg: 3.0,
            subtypes: all,
            l3: true,
            vertical: true,
            lplc2: true,
            lc10: true,
            standard: true,
            feedback: true,
        },
    }
}

/// Normalised brain-box position of a column cell of one eye: lateral by
/// neuropil (lamina outermost), retinotopic in x (front columns anterior)
/// and z (elevation).
fn op_pos(sign: f64, neuropil: f64, az: f64, el: f64, depth: f64) -> [f64; 3] {
    [
        0.25 - 0.006 * (az * sign),
        sign * (neuropil - depth),
        0.006 * el,
    ]
}

struct Column {
    az: f64,
    el: f64,
}

/// Offsets of neighbour `n` from column `c` on the tangent plane (deg).
fn offset(c: &Column, n: &Column) -> (f64, f64) {
    ((n.az - c.az) * c.el.to_radians().cos(), n.el - c.el)
}

/// Neighbours of `c` lying along `dir` (cosine > 0.45, about one spacing
/// away), with weights summing to 1.
fn neighbours_along(cols: &[Column], c: usize, dir: (f64, f64), dphi: f64) -> Vec<(usize, f64)> {
    let mut out = Vec::new();
    for (j, n) in cols.iter().enumerate() {
        if j == c {
            continue;
        }
        let (dx, dy) = offset(&cols[c], n);
        let d = (dx * dx + dy * dy).sqrt();
        if d < 0.5 * dphi || d > 1.3 * dphi {
            continue;
        }
        let cos = (dx * dir.0 + dy * dir.1) / d;
        if cos > 0.45 {
            out.push((j, cos));
        }
    }
    let sum: f64 = out.iter().map(|x| x.1).sum();
    out.iter_mut().for_each(|x| x.1 /= sum.max(1e-12));
    out
}

/// Builds the insect pathway for `body` at `depth`.
pub fn build(body: &BodySpec, depth: PathwayDepth) -> Result<Fragment, String> {
    let cam = body.cameras.first().ok_or("insect vision needs a camera")?;
    let t = tier(depth);
    let gain = 1.0;
    let rt = release_tonic;
    let lattice = OmmatidiaLattice::for_camera(cam, t.dphi_deg, 10.0, 0.3, 17);
    let mut f = Fragment::new();
    let dn: InsectCentre = hubs::insect_centre(&mut f);

    // ---------------------------------------------------------- types
    let rest_from_lamina = 0.5 * MED_LAM_MV;
    let lam_tonic = rt(0.5) + LAM_R_MV * R_REST;
    f.ty("Lamina:L1", exact(graded(10.0, 20.0, lam_tonic)));
    let mut l2 = exact(graded(10.0, 20.0, lam_tonic));
    l2.insert("stp_enabled".into(), json!(true));
    l2.insert("stp_u".into(), json!(0.5));
    l2.insert("stp_tau_rec_ms".into(), json!(300.0));
    l2.insert("stp_tau_facil_ms".into(), json!(5.0));
    f.ty("Lamina:L2", l2);
    f.ty("Lamina:L3", exact(graded(20.0, 20.0, lam_tonic)));
    // ON cells are disinhibited by light; OFF cells excited by dark.
    f.ty(
        "Medulla:Mi1",
        exact(graded(10.0, 20.0, rt(0.5) + rest_from_lamina)),
    );
    f.ty(
        "Medulla:Tm3",
        exact(graded(8.0, 20.0, rt(0.5) + rest_from_lamina)),
    );
    f.ty(
        "Medulla:Mi4_GABA",
        exact(graded(100.0, 20.0, rt(0.5) + rest_from_lamina)),
    );
    f.ty(
        "Medulla:Mi9",
        exact(graded(40.0, 20.0, rt(0.5) - rest_from_lamina)),
    );
    f.ty(
        "Medulla:Tm1",
        exact(graded(10.0, 20.0, rt(0.5) - rest_from_lamina)),
    );
    f.ty(
        "Medulla:Tm2",
        exact(graded(8.0, 20.0, rt(0.5) - rest_from_lamina)),
    );
    f.ty(
        "Medulla:Tm9",
        exact(graded(80.0, 20.0, rt(0.5) - rest_from_lamina)),
    );
    f.ty(
        "Lobula:CT1_GABA",
        exact(graded(40.0, 20.0, rt(0.5) - rest_from_lamina)),
    );
    if t.feedback {
        f.ty(
            "Medulla:C3_GABA",
            exact(graded(20.0, 20.0, rt(0.5) - rest_from_lamina)),
        );
    }
    let s = if t.standard { 1.0 } else { 0.0 };
    let t4_rest = 0.5 * (T4_MI1 - T4_MI4 + s * (T4_TM3 - T4_MI9));
    let t5_rest = 0.5 * (T5_TM1 + T5_TM9 + s * (T5_TM2 - T5_CT1));
    f.ty("LobulaPlate:T4", spiking("RS", T4_REST - t4_rest));
    f.ty("LobulaPlate:T5", spiking("RS", T5_REST - t5_rest));
    f.ty("LobulaPlate:HS", exact(graded(20.0, 20.0, rt(0.3))));
    f.ty("LobulaPlate:VS", exact(graded(20.0, 20.0, rt(0.3))));
    f.ty("LobulaPlate:LPi_glutamate", exact(graded(20.0, 20.0, 0.0)));
    f.ty("Lobula:LPLC2", spiking("RS", 0.0));
    f.ty("Lobula:LC4", spiking("RS", 0.0));
    f.ty("Lobula:LC10a", spiking("RS", 0.0));
    f.ty("Lobula:LC11", spiking("RS", 0.0));
    f.ty("Lobula:wide_field_GABA", exact(graded(60.0, 20.0, 0.0)));

    for (ty, off) in REST_OFFSETS {
        if let Some(bio) = f.types.get_mut(*ty) {
            let v = bio
                .get("tonic_current")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            bio.insert("tonic_current".into(), json!(v + off));
        }
    }

    let mut counts = Map::new();
    let mut t4t5_all: Vec<Vec<(String, usize, char)>> = Vec::new();
    let mut lplc2_all: Vec<Vec<String>> = Vec::new();
    for (e, eye) in lattice.eyes.iter().enumerate() {
        let sign = if eye.side == "left" { 1.0 } else { -1.0 };
        let el_ = &eye.side[..1];
        let cols: Vec<Column> = eye
            .ommatidia
            .iter()
            .map(|o| Column {
                az: o.az_rad.to_degrees(),
                el: o.el_rad.to_degrees(),
            })
            .collect();
        let pts: Vec<(f64, f64)> = cols.iter().map(|c| (c.az, c.el)).collect();
        let n = cols.len();
        let name = |region: &str, ty: &str, i: usize| format!("vis.{region}.{ty}.{el_}{i:04}");
        let a = |i: usize| {
            attrs(&[
                ("az_deg", json!(cols[i].az)),
                ("el_deg", json!(cols[i].el)),
                ("eye", json!(eye.side)),
            ])
        };

        // ------------------------------------------------ retina + lamina
        let mut r = Vec::with_capacity(n);
        for (i, o) in eye.ommatidia.iter().enumerate() {
            r.push(f.sensor(
                format!("{}.R1-6.{}.{:04}", cam.name, eye.side, o.id),
                "vision",
                "photoreceptor",
                json!({"receptor": "R1-6", "camera": cam.name, "eye": eye.side, "az_deg": cols[i].az,
                       "el_deg": cols[i].el, "acceptance_fwhm_deg": lattice.acceptance_fwhm_rad.to_degrees(),
                       "hex": o.hex, "pale": o.pale, "polarity": "light_high", "model": "insect_R1-6"}),
            ));
        }
        let lam = |f: &mut Fragment, ty: &str, depth_: f64| -> Vec<String> {
            (0..n)
                .map(|i| {
                    let c = f.cell(
                        name("lamina", ty, i),
                        &format!("Lamina:{ty}"),
                        "lamina",
                        op_pos(sign, 0.95, cols[i].az, cols[i].el, depth_),
                        a(i),
                    );
                    f.sense(&r[i], &c, w_sensor(-LAM_R_MV, gain));
                    c
                })
                .collect()
        };
        let l1 = lam(&mut f, "L1", 0.0);
        let l2 = lam(&mut f, "L2", 0.01);
        let l3 = if t.l3 {
            lam(&mut f, "L3", 0.02)
        } else {
            l2.clone()
        };

        // ------------------------------------------------ medulla
        let med =
            |f: &mut Fragment, ty: &str, src: &[String], mv: f64, depth_: f64| -> Vec<String> {
                (0..n)
                    .map(|i| {
                        // Type names carry GABA where it is the transmitter
                        // (the runtime's growth reads Dale's sign from them).
                        let gaba = format!("Medulla:{ty}_GABA");
                        let tyn = if f.types.contains_key(&gaba) {
                            gaba
                        } else {
                            format!("Medulla:{ty}")
                        };
                        let c = f.cell(
                            name("medulla", ty, i),
                            &tyn,
                            "medulla",
                            op_pos(sign, 0.8, cols[i].az, cols[i].el, depth_),
                            a(i),
                        );
                        f.connect(&src[i], &c, w_drive(mv, gain));
                        c
                    })
                    .collect()
            };
        let mi1 = med(&mut f, "Mi1", &l1, -MED_LAM_MV, 0.0);
        let mi4 = med(&mut f, "Mi4", &l1, -MED_LAM_MV, 0.01);
        let tm1 = med(&mut f, "Tm1", &l2, MED_LAM_MV, 0.02);
        let tm9 = med(&mut f, "Tm9", &l3, MED_LAM_MV, 0.03);
        let (mut tm3, mut mi9, mut tm2, mut ct1) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        if t.standard {
            // Tm3 pools L1 over the centre and its six neighbours.
            for i in 0..n {
                let c = f.cell(
                    name("medulla", "Tm3", i),
                    "Medulla:Tm3",
                    "medulla",
                    op_pos(sign, 0.8, cols[i].az, cols[i].el, 0.04),
                    a(i),
                );
                let near = within(&pts, cols[i].az, cols[i].el, 1.2 * t.dphi_deg);
                let gs: Vec<f64> = near
                    .iter()
                    .map(|(_, d)| gauss(*d, 0.8 * t.dphi_deg))
                    .collect();
                let sum: f64 = gs.iter().sum();
                for ((j, _), g) in near.iter().zip(&gs) {
                    f.connect(&l1[*j], &c, w_drive(-MED_LAM_MV * g / sum, gain));
                }
                tm3.push(c);
            }
            mi9 = med(&mut f, "Mi9", &l3, MED_LAM_MV, 0.05);
            tm2 = med(&mut f, "Tm2", &l2, MED_LAM_MV, 0.06);
            // CT1: one amacrine with a compartment per column (Meier &
            // Borst 2019), fed by the OFF centre.
            for i in 0..n {
                let c = f.cell(
                    name("lobula", "CT1", i),
                    "Lobula:CT1_GABA",
                    "lobula",
                    op_pos(sign, 0.68, cols[i].az, cols[i].el, 0.0),
                    a(i),
                );
                f.connect(&tm1[i], &c, w_drive(MED_LAM_MV, gain));
                ct1.push(c);
            }
            for i in 0..n.saturating_sub(1) {
                let (x, y) = (ct1[i].clone(), ct1[i + 1].clone());
                f.gap(&x, &y, 0.02);
            }
        }
        if t.feedback {
            // C3: GABAergic medulla-to-lamina feedback onto L1/L2.
            let c3 = med(&mut f, "C3", &l2, MED_LAM_MV, 0.07);
            for i in 0..n {
                f.connect(&c3[i], &l1[i], w_drive(-2.0, gain));
                f.connect(&c3[i], &l2[i], w_drive(-2.0, gain));
            }
        }

        // ------------------------------------------------ T4 / T5
        let mut t4t5: Vec<(String, usize, char)> = Vec::new();
        for &sub in t.subtypes {
            let dir = direction(sub, sign);
            let up = |c: usize| neighbours_along(&cols, c, (-dir.0, -dir.1), t.dphi_deg);
            let down = |c: usize| neighbours_along(&cols, c, dir, t.dphi_deg);
            for c in 0..n {
                let (u, d) = (up(c), down(c));
                if u.is_empty() || d.is_empty() {
                    continue;
                }
                let pos = op_pos(sign, 0.62, cols[c].az, cols[c].el, 0.0);
                let mut at = a(c);
                at.insert("preferred".into(), json!(sub.to_string()));
                let t4 = f.cell(
                    name("lobula_plate", &format!("T4{sub}"), c),
                    "LobulaPlate:T4",
                    "lobula_plate",
                    pos,
                    at.clone(),
                );
                f.connect(&mi1[c], &t4, w_drive(T4_MI1, gain));
                for (j, w) in &d {
                    f.connect(&mi4[*j], &t4, w_drive(-T4_MI4 * w, gain));
                }
                let t5 = f.cell(
                    name("lobula_plate", &format!("T5{sub}"), c),
                    "LobulaPlate:T5",
                    "lobula_plate",
                    pos,
                    at,
                );
                f.connect(&tm1[c], &t5, w_drive(T5_TM1, gain));
                for (j, w) in &u {
                    f.connect(&tm9[*j], &t5, w_drive(T5_TM9 * w, gain));
                }
                if t.standard {
                    f.connect(&tm3[c], &t4, w_drive(T4_TM3, gain));
                    for (j, w) in &u {
                        f.connect(&mi9[*j], &t4, w_drive(-T4_MI9 * w, gain));
                    }
                    f.connect(&tm2[c], &t5, w_drive(T5_TM2, gain));
                    for (j, w) in &d {
                        f.connect(&ct1[*j], &t5, w_drive(-T5_CT1 * w, gain));
                    }
                }
                t4t5.push((t4, c, sub));
                t4t5.push((t5, c, sub));
            }
        }

        // ------------------------------------------------ lobula plate
        // Motion-opponent LPi interneurons, one per layer and eye: LPi_x
        // pools layer x and inhibits the cells of the opposite layer.
        let mut lpi = std::collections::BTreeMap::new();
        for &sub in t.subtypes {
            let c = f.cell(
                format!("vis.lobula_plate.LPi_{sub}.{el_}0000"),
                "LobulaPlate:LPi_glutamate",
                "lobula_plate",
                op_pos(sign, 0.6, 0.0, 0.0, 0.03),
                attrs(&[("eye", json!(eye.side)), ("layer", json!(sub.to_string()))]),
            );
            let members: Vec<&String> = t4t5.iter().filter(|x| x.2 == sub).map(|x| &x.0).collect();
            let w = 14.0 / members.len().max(1) as f64 * 4.0;
            for m in members {
                f.connect(m, &c, w_drive_hz(w, gain, PN_RATE_HZ));
            }
            lpi.insert(sub, c);
        }
        // Tangential cells: HS (horizontal, front-to-back) and VS
        // (downward); three of each at the standard tier (HSN/HSE/HSS by
        // elevation, VS by azimuth), one otherwise.
        let tangential = |f: &mut Fragment,
                          kind: &str,
                          sub: char,
                          bands: &[(&str, f64, f64)],
                          by_el: bool|
         -> Vec<String> {
            let mut out = Vec::new();
            for (k, (label, lo, hi)) in bands.iter().enumerate() {
                let c = f.cell(
                    format!("vis.lobula_plate.{kind}{label}.{el_}{k:04}"),
                    &format!("LobulaPlate:{kind}"),
                    "lobula_plate",
                    op_pos(sign, 0.55, 0.0, (lo + hi) / 2.0, 0.0),
                    attrs(&[("eye", json!(eye.side))]),
                );
                let members: Vec<&String> = t4t5
                    .iter()
                    .filter(|x| {
                        x.2 == sub && {
                            let v = if by_el {
                                cols[x.1].el
                            } else {
                                cols[x.1].az * sign
                            };
                            v >= *lo && v < *hi
                        }
                    })
                    .map(|x| &x.0)
                    .collect();
                let w = 12.0 / members.len().max(1) as f64 * 4.0;
                for m in members {
                    f.connect(m, &c, w_drive_hz(w, gain, PN_RATE_HZ));
                }
                if let Some(inh) = lpi.get(&opposite(sub)) {
                    f.connect(inh, &c, w_drive(-10.0, gain));
                }
                out.push(c);
            }
            out
        };
        let hs_bands: Vec<(&str, f64, f64)> = if t.standard {
            vec![("N", 7.0, 90.0), ("E", -7.0, 7.0), ("S", -90.0, -7.0)]
        } else {
            vec![("", -90.0, 90.0)]
        };
        let hs = tangential(&mut f, "HS", 'a', &hs_bands, true);
        let vs = if t.vertical {
            let vs_bands: Vec<(&str, f64, f64)> = if t.standard {
                vec![("1", 12.0, 90.0), ("2", 0.0, 12.0), ("3", -90.0, 0.0)]
            } else {
                vec![("", -90.0, 90.0)]
            };
            tangential(&mut f, "VS", 'd', &vs_bands, false)
        } else {
            Vec::new()
        };
        let side = e; // 0 left, 1 right
        for h in &hs {
            // Optomotor yaw: strong enough to steer against the bilateral
            // LC drive of wide-field motion (closed loop +15 deg with it).
            f.connect(h, &dn.steer[side], w_drive(24.0, gain));
        }

        // ------------------------------------------------ lobula
        let t4t5_pts: Vec<(f64, f64)> = t4t5.iter().map(|x| (cols[x.1].az, cols[x.1].el)).collect();
        let lc4 = f.cell(
            format!("vis.lobula.LC4.{el_}0000"),
            "Lobula:LC4",
            "lobula",
            op_pos(sign, 0.68, 0.0, 0.0, 0.03),
            attrs(&[("eye", json!(eye.side))]),
        );
        {
            let t5s: Vec<&String> = t4t5
                .iter()
                .filter(|x| x.0.contains(".T5"))
                .map(|x| &x.0)
                .collect();
            let w = 14.0 / t5s.len().max(1) as f64 * 6.0;
            for m in t5s {
                f.connect(m, &lc4, w_drive_hz(w, gain, T4T5_RATE_HZ));
            }
            f.connect(&lc4, &dn.escape[side], w_drive_hz(10.0, gain, PN_RATE_HZ));
            // Looming on one side turns the animal away (LC4 -> giant fibre
            // and contralateral steering; von Reyn et al. 2017).
            f.connect(&lc4, &dn.steer[1 - side], w_drive_hz(8.0, gain, PN_RATE_HZ));
        }
        let mut lplc2 = Vec::new();
        if t.lplc2 {
            // Tiled at ~16 deg; arms out to 2 sigma = 24 deg.
            let sigma = 12.0;
            let (az0, az1) = (
                cols.iter().map(|c| c.az).fold(f64::MAX, f64::min),
                cols.iter().map(|c| c.az).fold(f64::MIN, f64::max),
            );
            let (el0, el1) = (
                cols.iter().map(|c| c.el).fold(f64::MAX, f64::min),
                cols.iter().map(|c| c.el).fold(f64::MIN, f64::max),
            );
            let mut k = 0;
            let mut el = el0 + 8.0;
            while el <= el1 - 4.0 {
                let mut az = az0 + 8.0;
                while az <= az1 - 4.0 {
                    let c = f.cell(
                        format!("vis.lobula.LPLC2.{el_}{k:04}"),
                        "Lobula:LPLC2",
                        "lobula",
                        op_pos(sign, 0.68, az, el, 0.05),
                        attrs(&[
                            ("eye", json!(eye.side)),
                            ("az_deg", json!(az)),
                            ("el_deg", json!(el)),
                        ]),
                    );
                    let mut ws = Vec::new();
                    for (j, d) in within(&t4t5_pts, az, el, 2.0 * sigma) {
                        let (dx, dy) = (
                            (t4t5_pts[j].0 - az) * el.to_radians().cos(),
                            t4t5_pts[j].1 - el,
                        );
                        if d < 0.5 * t.dphi_deg {
                            continue;
                        }
                        let p = direction(t4t5[j].2, sign);
                        let cos = (dx * p.0 + dy * p.1) / d;
                        if cos > 0.5 {
                            ws.push((t4t5[j].0.clone(), cos * gauss(d, sigma)));
                        }
                    }
                    let sum: f64 = ws.iter().map(|x| x.1).sum();
                    for (pre, g) in ws {
                        f.connect(
                            &pre,
                            &c,
                            w_drive_hz(40.0 * g / sum.max(1e-9), gain, T4T5_RATE_HZ),
                        );
                    }
                    // Wide-field motion of any direction suppresses it.
                    // (Mauss et al. 2015: LPi motion-opponent inhibition.)
                    for inh in lpi.values() {
                        f.connect(inh, &c, w_drive(-36.0, gain));
                    }
                    f.connect(&c, &dn.escape[side], w_drive_hz(10.0, gain, PN_RATE_HZ));
                    f.connect(&c, &dn.steer[1 - side], w_drive_hz(10.0, gain, PN_RATE_HZ));
                    lplc2.push(c);
                    k += 1;
                    az += 16.0;
                }
                el += 16.0;
            }
        }
        if t.lc10 {
            let wide = f.cell(
                format!("vis.lobula.wide_field_inh.{el_}0000"),
                "Lobula:wide_field_GABA",
                "lobula",
                op_pos(sign, 0.7, 0.0, 0.0, 0.06),
                attrs(&[("eye", json!(eye.side))]),
            );
            let w = 14.0 / t4t5.len().max(1) as f64 * 4.0;
            for m in &t4t5 {
                f.connect(&m.0, &wide, w_drive_hz(w, gain, T4T5_RATE_HZ));
            }
            let small =
                |f: &mut Fragment, ty: &str, spacing: f64, sigma: f64, off_only: bool| -> usize {
                    // Sites on a coarser hex sub-lattice: every step-th
                    // column in both axial directions.
                    let step = ((spacing / t.dphi_deg).round() as i32).max(1);
                    let mut k = 0;
                    for i in 0..n {
                        let [q, r] = eye.ommatidia[i].hex;
                        if q.rem_euclid(step) != 0 || r.rem_euclid(step) != 0 {
                            continue;
                        }
                        let (az, el) = (cols[i].az, cols[i].el);
                        let c = f.cell(
                            format!("vis.lobula.{ty}.{el_}{k:04}"),
                            &format!("Lobula:{ty}"),
                            "lobula",
                            op_pos(sign, 0.68, az, el, 0.08),
                            attrs(&[
                                ("eye", json!(eye.side)),
                                ("az_deg", json!(az)),
                                ("el_deg", json!(el)),
                            ]),
                        );
                        let near: Vec<(usize, f64)> = within(&t4t5_pts, az, el, 2.0 * sigma)
                            .into_iter()
                            .filter(|(j, _)| !off_only || t4t5[*j].0.contains(".T5"))
                            .collect();
                        let gs: Vec<f64> = near.iter().map(|(_, d)| gauss(*d, sigma)).collect();
                        let sum: f64 = gs.iter().sum();
                        for ((j, _), g) in near.iter().zip(&gs) {
                            f.connect(
                                &t4t5[*j].0,
                                &c,
                                w_drive_hz(30.0 * g / sum.max(1e-9), gain, T4T5_RATE_HZ),
                            );
                        }
                        f.connect(&wide, &c, w_drive(-42.0, gain));
                        if ty == "LC10a" {
                            f.connect(&c, &dn.steer[side], w_drive_hz(8.0, gain, PN_RATE_HZ));
                        }
                        f.connect(&c, &dn.approach[side], w_drive_hz(6.0, gain, PN_RATE_HZ));
                        k += 1;
                    }
                    k
                };
            let n10 = small(&mut f, "LC10a", 9.0, 6.0, false);
            counts.insert(format!("LC10a_{el_}"), json!(n10));
            if t.standard {
                let n11 = small(&mut f, "LC11", 9.0, 4.0, true);
                counts.insert(format!("LC11_{el_}"), json!(n11));
            }
        }
        counts.insert(format!("columns_{el_}"), json!(n));
        counts.insert(format!("vs_{el_}"), json!(vs.len()));
        t4t5_all.push(t4t5);
        lplc2_all.push(lplc2);
    }
    let mut meta = Map::new();
    meta.insert("dphi_deg".into(), json!(t.dphi_deg));
    meta.insert("columns".into(), Value::Object(counts));
    meta.insert(
        "lattice".into(),
        serde_json::to_value(&lattice).map_err(|e| e.to_string())?,
    );
    meta.insert("depth".into(), json!(depth.name()));
    meta.insert(
        "t4t5".into(),
        json!(t4t5_all.iter().map(Vec::len).sum::<usize>()),
    );
    meta.insert(
        "lplc2".into(),
        json!(lplc2_all.iter().map(Vec::len).sum::<usize>()),
    );
    f.meta.insert("vision_insect".into(), Value::Object(meta));
    f.validate()?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_hexapod_optic_lobe_has_every_stage() {
        let f = build(&BodySpec::freenove_hexapod(), PathwayDepth::Standard).unwrap();
        let c = f.stage_counts();
        for stage in [
            "vis.lamina.L1",
            "vis.lamina.L3",
            "vis.medulla.Mi1",
            "vis.medulla.Mi9",
            "vis.medulla.Tm9",
            "vis.lobula_plate.T4a",
            "vis.lobula_plate.T5d",
            "vis.lobula_plate.HSN",
            "vis.lobula_plate.VS2",
            "vis.lobula.LPLC2",
            "vis.lobula.LC10a",
            "vis.lobula.LC11",
            "vis.lobula.CT1",
            "loco.dn.DNa02",
        ] {
            assert!(
                c.get(stage).copied().unwrap_or(0) > 0,
                "missing {stage}: {c:?}"
            );
        }
        // R1-6 inverts onto the lamina; L1 inverts again onto Mi1 (ON).
        let l1 = f
            .cells_with_prefix("vis.lamina.L1.")
            .next()
            .unwrap()
            .name
            .clone();
        assert!(f.sense_edges().filter(|e| e.1 == l1).all(|e| e.2 < 0.0));
        let mi1 = f
            .cells_with_prefix("vis.medulla.Mi1.")
            .next()
            .unwrap()
            .name
            .clone();
        assert!(f.syn_edges().filter(|e| e.1 == mi1).all(|e| e.2 < 0.0));
        // A left-eye T4a (front-to-back = towards +az) gets Mi4 from the
        // column on its +az side and Mi9 from the -az side.
        let t4 = f
            .cells_with_prefix("vis.lobula_plate.T4a.l")
            .next()
            .unwrap();
        let az = t4.attr_f64("az_deg").unwrap();
        for (pre, _, w) in f.syn_edges().filter(|e| e.1 == t4.name) {
            let p = f.cell_ref(pre).unwrap();
            if pre.contains(".Mi4.") {
                assert!(p.attr_f64("az_deg").unwrap() > az && w < 0.0);
            }
            if pre.contains(".Mi9.") {
                assert!(p.attr_f64("az_deg").unwrap() < az && w < 0.0);
            }
        }
        let reflex = build(&BodySpec::freenove_hexapod(), PathwayDepth::Reflex).unwrap();
        assert!(reflex.cells.len() < f.cells.len());
        assert!(!reflex.stage_counts().contains_key("vis.lobula_plate.T4c"));
    }
}
