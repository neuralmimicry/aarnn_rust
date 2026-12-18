// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Integration centres shared by several senses.
//!
//! # Primate: superior colliculus and brainstem gaze generator
//!
//! The SC holds a retinotopic, log-polar map of visual space (Ottes, Van
//! Gisbergen & Eggermont 1986). Its superficial layer is visual
//! ([`SC_SUP`]); its intermediate/deep layers ([`SC_DEEP`]) are a
//! multisensory motor map (visual, auditory and somatosensory maps in
//! register; Stein & Meredith 1993) whose activity at a site encodes an
//! orienting movement towards that site (Robinson 1972; Lee, Rohrer &
//! Sparks 1988). Superficial cells excite the deep cells below them (Isa
//! 2002). Rostral sites are the fixation zone ([`SC_FIX`]; Munoz & Wurtz
//! 1993): tonically active, they excite the omnipause neurons, which hold
//! the burst generators silent; caudal activity inhibits the fixation zone
//! through local interneurons and releases a movement.
//!
//! The NAO cannot move its cameras in the head, so orienting is by head
//! movement: SC -> tectoreticulospinal pathway -> head (Isa & Sasaki 2002;
//! Corneil et al. 2002 evoked head movements from SC stimulation). The
//! reticular burst generator (excitatory and inhibitory burst neurons, EBN /
//! IBN, gated by omnipause neurons, OPN) turns the SC site into a burst whose
//! size grows with the site's horizontal / vertical component (spatial to
//! temporal transformation). A neural integrator (interstitial nucleus of
//! Cajal for the head) turns bursts into the tonic level that holds the head
//! position. It is built as a staircase of bistable cells (Koulakov et al.
//! 2002, Nat Neurosci 5:775; Goldman et al. 2003): robust, unlike a tuned
//! line attractor. A corollary discharge from the burst neurons suppresses
//! the superficial visual map during the movement (saccadic suppression;
//! Wurtz 2008), so self-motion does not retrigger orienting.
//!
//! Other senses join the deep map with [`project_to_sc`] (auditory space map
//! from the inferior colliculus, echolocation, touch).
//!
//! # Insect: descending steering / escape / backing / approach centre
//!
//! Lateralised descending neurons (fly classes): DNa02 for ipsilateral
//! turning (Rayshubskiy et al. 2020), DNp01 = giant fibre for escape (von
//! Reyn et al. 2014), MDN moonwalkers for backward walking (Bidaye et al.
//! 2014), DNp09 for forward walking / approach (Bidaye et al. 2020). MDN and
//! DNp09 inhibit each other; the giant fibre drives backing and stops
//! approach. Vision (LPLC2/LC4 -> GF, LC10/LC11 and HS -> DNa02), sonar and
//! odour project onto these ports.

use serde_json::{Map, Value, json};

use crate::fragment::{Fragment, HubPort, attrs, graded, spiking, w_drive, w_drive_hz};
use crate::framework::PathwayDepth;

pub const SC_SUP: &str = "sc.sup";
pub const SC_DEEP: &str = "sc.deep";
pub const SC_FIX: &str = "sc.fix";
pub const INSECT_STEER: &str = "insect.steer";
pub const INSECT_ESCAPE: &str = "insect.escape";
pub const INSECT_BACKUP: &str = "insect.backup";
pub const INSECT_APPROACH: &str = "insect.approach";

/// Spiking rate the SC weights are calibrated for (Hz).
pub const SC_RATE_HZ: f64 = 60.0;
/// Half-width (deg az) of the deep SC map around the fovea.
pub const DEEP_AZ_HALF_DEG: f64 = 90.0;
/// Eccentricity at which the saccade-vector weights saturate (deg).
pub const GAZE_CODE_ECC_DEG: f64 = 60.0;
/// Radius of the focal deep-SC population that codes one saccade (deg).
pub const POP_RADIUS_DEG: f64 = 10.0;

/// What [`primate_sc`] built.
#[derive(Debug, Clone)]
pub struct ScHandles {
    pub opn: Vec<String>,
    pub ebn: [String; 4],
    pub ibn: [String; 4],
    pub integrator: [Vec<String>; 4],
    pub corollary: String,
    pub fovea: (f64, f64),
}

/// Direction index of the four burst generators.
pub const LEFT: usize = 0;
pub const RIGHT: usize = 1;
pub const UP: usize = 2;
pub const DOWN: usize = 3;
const DIRS: [&str; 4] = ["left", "right", "up", "down"];

/// Layout of one SC site: map position (az, el) and its anatomical place.
fn sc_pos(az: f64, el: f64, fovea: (f64, f64), layer: f64) -> [f64; 3] {
    // Dorsal midbrain, each side maps the contralateral field (the left SC
    // sees the right hemifield). Rostral = near the fovea.
    let de = ((az - fovea.0).powi(2) + (el - fovea.1).powi(2)).sqrt();
    let u = (1.0 + de / 3.0).ln() / (1.0f64 + 60.0 / 3.0).ln();
    let side = if az - fovea.0 >= 0.0 { -1.0 } else { 1.0 };
    let v = ((el - fovea.1).atan2((az - fovea.0).abs().max(1e-6))) / std::f64::consts::PI;
    [
        -0.25 - 0.15 * u,
        side * (0.05 + 0.1 * (1.0 - v.abs())),
        0.25 + 0.1 * v - layer,
    ]
}

/// Builds the primate SC and head-gaze generator over the field spanned by
/// `field` ((az_min, az_max), (el_min, el_max)), fovea at `fovea`. `gaze` are
/// the body's yaw and pitch outputs (e.g. HeadYaw, HeadPitch), driven in
/// pulse-density position code around their rest value; `range_deg` is the
/// gaze range the integrators span on each side.
pub fn primate_sc(
    frag: &mut Fragment,
    field: ((f64, f64), (f64, f64)),
    fovea: (f64, f64),
    gaze: &[String],
    joint_span_deg: [f64; 2],
    range_deg: f64,
    depth: PathwayDepth,
) -> ScHandles {
    let gain = 1.0;
    frag.ty("SC:sup_vis", spiking("RS", 0.0));
    frag.ty("SC:deep_burst", spiking("CH", 0.0));
    frag.ty("SC:deep_inh_GABA", spiking("FS", 0.0));
    frag.ty("SC:fix", spiking("RS", 4.0));
    // Omnipause neurons fire tonically at 60-200 Hz during fixation
    // (Evinger et al. 1982); at 9 mV/ms they ran at ~35 Hz and could not
    // gate the EBNs (depth 1 + inhibitory reversal, hearing-pathway probe).
    frag.ty("BS:opn_glycine", spiking("RS", 18.0));
    frag.ty("BS:ebn", spiking("RS", 0.0));
    frag.ty("BS:ibn_glycine", spiking("FS", 0.0));
    frag.ty("BS:corollary_GABA", graded(15.0, 20.0, 0.0));

    // Map sites: uniform on the SC's log-polar map (Ottes et al. 1986:
    // u = ln(1 + e / A), A = 3 deg), so the visual spacing is k (e + A) with
    // k the map step in log units (s0 = k A at the fovea).
    let (s0, fix_ecc) = match depth {
        PathwayDepth::Reflex => (1.5, 3.0),
        PathwayDepth::Core => (1.0, 2.5),
        PathwayDepth::Standard => (0.75, 2.0),
        PathwayDepth::Detailed => (0.5, 1.5),
    };
    let ((az0, az1), (el0, el1)) = field;
    let visual = |az: f64, el: f64| az >= az0 && az <= az1 && el >= el0 && el <= el1;
    // The deep (multisensory) layers map well beyond the visual field: the
    // whole contralateral hemifield for sound and touch (Middlebrooks &
    // Knudsen 1984; King & Hutchings 1987). Deep-only sites have no
    // superficial (visual) partner.
    let deep_field = |az: f64, el: f64| {
        (az - fovea.0).abs() <= DEEP_AZ_HALF_DEG
            && el >= (el0 - 30.0).max(-60.0)
            && el <= (el1 + 30.0).min(60.0)
    };
    let sites = crate::lattice::PrimateRetinaLattice::rings(fovea, s0, 3.0, 1.0, 120.0, deep_field);
    let mut deep = Vec::new();
    let mut fix = Vec::new();
    for (i, (az, el, ecc, _)) in sites.iter().copied().enumerate() {
        let a = attrs(&[
            ("az_deg", json!(az)),
            ("el_deg", json!(el)),
            ("ecc_deg", json!(ecc)),
        ]);
        let sup = visual(az, el).then(|| {
            let sup = frag.cell(
                format!("vis.sc_sup.vis.{i:04}"),
                "SC:sup_vis",
                "sc_sup",
                sc_pos(az, el, fovea, 0.0),
                a.clone(),
            );
            frag.hub_add(
                SC_SUP,
                HubPort {
                    cell: sup.clone(),
                    az_deg: Some(az),
                    el_deg: Some(el),
                    side: None,
                },
            );
            sup
        });
        if ecc <= fix_ecc {
            let f = frag.cell(
                format!("sc.sc_deep.fix.{i:04}"),
                "SC:fix",
                "sc_deep",
                sc_pos(az, el, fovea, 0.04),
                a,
            );
            if let Some(sup) = &sup {
                frag.connect(sup, &f, w_drive_hz(6.0, gain, SC_RATE_HZ));
            }
            frag.hub_add(
                SC_FIX,
                HubPort {
                    cell: f.clone(),
                    az_deg: Some(az),
                    el_deg: Some(el),
                    side: None,
                },
            );
            fix.push((f, az, el));
        } else {
            let b = frag.cell(
                format!("sc.sc_deep.burst.{i:04}"),
                "SC:deep_burst",
                "sc_deep",
                sc_pos(az, el, fovea, 0.04),
                a,
            );
            // Superficial -> deep at the same site (Isa 2002).
            if let Some(sup) = &sup {
                frag.connect(sup, &b, w_drive_hz(9.0, gain, SC_RATE_HZ));
            }
            frag.hub_add(
                SC_DEEP,
                HubPort {
                    cell: b.clone(),
                    az_deg: Some(az),
                    el_deg: Some(el),
                    side: None,
                },
            );
            deep.push((b, az, el, ecc));
        }
    }
    // Local inhibition: one interneuron per ~4 deep sites, pooled from its
    // neighbourhood and inhibiting the wider map (short-range excitation,
    // long-range inhibition: a winner-take-most map; Trappenberg et al. 2001).
    let pool = (deep.len() / 4).max(1);
    let mut inh = Vec::new();
    for k in 0..pool {
        let (_, az, el, _) = &deep[(k * deep.len()) / pool];
        let n = frag.cell(
            format!("sc.sc_deep.inh.{k:04}"),
            "SC:deep_inh_GABA",
            "sc_deep",
            sc_pos(*az, *el, fovea, 0.06),
            attrs(&[("az_deg", json!(az)), ("el_deg", json!(el))]),
        );
        inh.push((n, *az, *el));
    }
    for (b, az, el, _) in &deep {
        for (n, iaz, iel) in &inh {
            let d = crate::lattice::angle_between((*az, *el), (*iaz, *iel));
            if d < 8.0 {
                frag.connect(b, n, w_drive_hz(4.0, gain, SC_RATE_HZ));
            }
        }
    }
    for (n, iaz, iel) in &inh {
        for (b, az, el, _) in &deep {
            let d = crate::lattice::angle_between((*az, *el), (*iaz, *iel));
            if d > 6.0 {
                frag.connect(n, b, w_drive_hz(-2.0, gain, SC_RATE_HZ));
            }
        }
        // Caudal activity suppresses the fixation zone.
        for (f, _, _) in &fix {
            frag.connect(n, f, w_drive_hz(-6.0, gain, SC_RATE_HZ));
        }
    }

    // Brainstem burst generator.
    let opn: Vec<String> = (0..2)
        .map(|k| {
            frag.cell(
                format!("sc.brainstem.opn.{k}"),
                "BS:opn_glycine",
                "brainstem",
                [-0.45, 0.0, -0.2 - 0.02 * k as f64],
                Map::new(),
            )
        })
        .collect();
    let ebn: Vec<String> = DIRS
        .iter()
        .enumerate()
        .map(|(k, d)| {
            frag.cell(
                format!("sc.brainstem.ebn_{d}.0"),
                "BS:ebn",
                "brainstem",
                [-0.42, side_y(k), -0.25],
                Map::new(),
            )
        })
        .collect();
    let ibn: Vec<String> = DIRS
        .iter()
        .enumerate()
        .map(|(k, d)| {
            frag.cell(
                format!("sc.brainstem.ibn_{d}.0"),
                "BS:ibn_glycine",
                "brainstem",
                [-0.43, side_y(k), -0.27],
                Map::new(),
            )
        })
        .collect();
    for (f, _, _) in &fix {
        for o in &opn {
            frag.connect(f, o, w_drive_hz(3.0, gain, SC_RATE_HZ));
        }
    }
    // Rostral fixation cells suppress the caudal (saccade) map, so the map
    // is silent while the eyes hold (mutual rostral-caudal competition;
    // Munoz & Istvan 1998).
    let nf = fix.len().max(1) as f64;
    for (f, _, _) in &fix {
        for (b, _, _, _) in &deep {
            frag.connect(f, b, w_drive_hz(-8.0 / nf, gain, SC_RATE_HZ));
        }
    }
    // A saccade is coded by a focal population of burst sites, not by one
    // cell: per-site weights onto the brainstem are divided by the mean
    // number of sites within one population radius, so a focal burst at the
    // design rate delivers the design drive (an unnormalised sum of the
    // whole map's spontaneous activity saturated every EBN).
    let n_act = {
        let tot: usize = deep
            .iter()
            .map(|(_, az, el, _)| {
                deep.iter()
                    .filter(|(_, a2, e2, _)| {
                        crate::lattice::angle_between((*az, *el), (*a2, *e2)) <= POP_RADIUS_DEG
                    })
                    .count()
            })
            .sum();
        (tot as f64 / deep.len().max(1) as f64).max(1.0)
    };
    // Saccade-vector weights grow with the site's eccentricity up to the
    // gaze range the generator codes; farther sites ask for the maximum.
    let max_ecc = GAZE_CODE_ECC_DEG;
    for (b, az, el, _) in &deep {
        // Burst cells inhibit the OPNs (through local inhibitory relays in
        // the reticular formation; folded into a direct inhibitory weight).
        for o in &opn {
            frag.connect(b, o, w_drive_hz(-3.0 * 4.0 / n_act, gain, SC_RATE_HZ));
        }
        let comp = [
            (az - fovea.0).max(0.0),
            (fovea.0 - az).max(0.0),
            (el - fovea.1).max(0.0),
            (fovea.1 - el).max(0.0),
        ];
        for (k, c) in comp.iter().enumerate() {
            if *c > 0.5 {
                frag.connect(
                    b,
                    &ebn[k],
                    w_drive_hz(
                        (14.0 * c.min(max_ecc) / max_ecc + 3.0) / n_act,
                        gain,
                        SC_RATE_HZ,
                    ),
                );
            }
        }
    }
    for k in 0..4 {
        for o in &opn {
            frag.connect(o, &ebn[k], w_drive_hz(-12.0, gain, 100.0));
            frag.connect(o, &ibn[k], w_drive_hz(-12.0, gain, 100.0));
        }
        frag.connect(&ebn[k], &ibn[k], w_drive_hz(10.0, gain, SC_RATE_HZ));
        // Push-pull: each IBN silences the opposite generator.
        let opp = k ^ 1;
        frag.connect(&ibn[k], &ebn[opp], w_drive_hz(-14.0, gain, SC_RATE_HZ));
    }

    // Corollary discharge -> superficial suppression.
    let cd = frag.cell(
        "sc.brainstem.corollary.0",
        "BS:corollary_GABA",
        "brainstem",
        [-0.35, 0.0, 0.0],
        Map::new(),
    );
    for e in &ebn {
        frag.connect(e, &cd, w_drive_hz(8.0, gain, SC_RATE_HZ));
    }
    for p in frag.hub(SC_SUP).to_vec() {
        frag.connect(&cd, &p.cell, w_drive(-8.0, gain));
    }

    // Neural integrators: per direction a chain of bistable plateau cells
    // held inside their bistable band. A burst switches on the first cell;
    // each further cell needs the burst AND its predecessor, so recruitment
    // advances while the burst lasts (integration of burst duration) and
    // stops with it. The opposite direction's inhibitory burst neurons
    // switch cells off, top steps first. Calibrated with the graded-cell
    // design equations (exact cells).
    let steps = match depth {
        PathwayDepth::Reflex => 4,
        PathwayDepth::Core => 6,
        PathwayDepth::Standard => 8,
        PathwayDepth::Detailed => 12,
    };
    let plateau = 30.0;
    let (lo, hi) = crate::fragment::bistable_band(plateau);
    let tonic = 0.5 * (lo + hi);
    let delta_on = hi - tonic;
    let delta_off = tonic - lo;
    let r_on = crate::fragment::steady_release(tonic, plateau, -20.0).max(0.05);
    let mut integ = crate::fragment::exact(graded(60.0, 20.0, tonic));
    integ.insert("graded_plateau_mv".into(), json!(plateau));
    frag.ty("BS:integrator", integ);
    let mut integrator: [Vec<String>; 4] = Default::default();
    for k in 0..4 {
        for s in 0..steps {
            let c = frag.cell(
                format!("sc.brainstem.int_{}.{s:02}", DIRS[k]),
                "BS:integrator",
                "brainstem",
                [-0.40, side_y(k), -0.15 - 0.01 * s as f64],
                attrs(&[("step", json!(s))]),
            );
            let burst = if s == 0 {
                1.4 * delta_on
            } else {
                0.65 * delta_on
            };
            frag.connect(&ebn[k], &c, w_drive_hz(burst, gain, SC_RATE_HZ));
            if s > 0 {
                let prev = integrator[k][s - 1].clone();
                frag.connect(&prev, &c, w_drive(0.65 * delta_on / r_on, gain));
            }
            let off = 1.2 * delta_off * (0.5 + s as f64 / steps as f64);
            frag.connect(&ibn[k ^ 1], &c, w_drive_hz(-off, gain, SC_RATE_HZ));
            integrator[k].push(c);
        }
    }
    let slope = crate::fragment::release_slope(0.5).max(1e-6);
    for (axis, out) in gaze.iter().enumerate().take(2) {
        let (pos, neg) = if axis == 0 { (LEFT, RIGHT) } else { (UP, DOWN) };
        // One step moves the joint by range/steps; in the position code
        // that is range/steps/span of the output's release range.
        let per_step = range_deg / steps as f64 / joint_span_deg[axis];
        let mv = per_step / slope / r_on;
        // HeadPitch is positive looking DOWN on the NAO, HeadYaw positive
        // to the left.
        let sign = if axis == 1 { -1.0 } else { 1.0 };
        for c in &integrator[pos] {
            frag.motor(c, out, w_drive(sign * mv, gain));
        }
        for c in &integrator[neg] {
            frag.motor(c, out, w_drive(-sign * mv, gain));
        }
    }
    frag.meta.insert(
        "sc".into(),
        json!({"sites": sites.len(), "fixation_sites": fix.len(), "deep_sites": deep.len(),
               "integrator_steps": steps, "gaze_range_deg": range_deg, "fovea": [fovea.0, fovea.1]}),
    );
    ScHandles {
        opn,
        ebn: [
            ebn[0].clone(),
            ebn[1].clone(),
            ebn[2].clone(),
            ebn[3].clone(),
        ],
        ibn: [
            ibn[0].clone(),
            ibn[1].clone(),
            ibn[2].clone(),
            ibn[3].clone(),
        ],
        integrator,
        corollary: cd,
        fovea,
    }
}

fn side_y(k: usize) -> f64 {
    match k {
        LEFT => 0.03,
        RIGHT => -0.03,
        UP => 0.01,
        _ => -0.01,
    }
}

/// Projects source cells with a space position onto an SC layer: Gaussian
/// in angular distance (`sigma_deg`), peak drive `mv` mV/ms at the sources'
/// rate `rate_hz`. Returns the number of synapses made.
pub fn project_to_sc(
    frag: &mut Fragment,
    sources: &[(String, f64, f64)],
    hub: &str,
    sigma_deg: f64,
    mv: f64,
    rate_hz: f64,
) -> usize {
    let ports = frag.hub(hub).to_vec();
    let mut made = 0;
    for (cell, az, el) in sources {
        for p in &ports {
            let (Some(paz), Some(pel)) = (p.az_deg, p.el_deg) else {
                continue;
            };
            let d = crate::lattice::angle_between((*az, *el), (paz, pel));
            if d <= 2.5 * sigma_deg {
                let g = (-(d * d) / (2.0 * sigma_deg * sigma_deg)).exp();
                frag.connect(cell, &p.cell, w_drive_hz(mv * g, 1.0, rate_hz));
                made += 1;
            }
        }
    }
    made
}

/// Cells of the insect descending centre, per side (left, right).
#[derive(Debug, Clone)]
pub struct InsectCentre {
    pub steer: [String; 2],
    pub escape: [String; 2],
    pub backup: [String; 2],
    pub approach: [String; 2],
}

/// Builds (or returns, if present) the insect descending centre.
pub fn insect_centre(frag: &mut Fragment) -> InsectCentre {
    let names = |t: &str| [format!("loco.dn.{t}.l"), format!("loco.dn.{t}.r")];
    let centre = InsectCentre {
        steer: names("DNa02"),
        escape: names("DNp01"),
        backup: names("MDN"),
        approach: names("DNp09"),
    };
    if frag.has_cell(&centre.steer[0]) {
        return centre;
    }
    frag.ty("DN:steer", spiking("RS", 0.0));
    frag.ty("DN:giant_fibre", spiking("IB", 0.0));
    frag.ty("DN:backup", spiking("RS", 0.0));
    frag.ty("DN:approach", spiking("RS", 0.0));
    let sides = ["left", "right"];
    for s in 0..2 {
        let y = if s == 0 { 0.08 } else { -0.08 };
        let side: Map<String, Value> = attrs(&[("side", json!(sides[s]))]);
        frag.cell(
            centre.steer[s].clone(),
            "DN:steer",
            "dn",
            [0.0, y, -0.6],
            side.clone(),
        );
        frag.cell(
            centre.escape[s].clone(),
            "DN:giant_fibre",
            "dn",
            [0.05, y * 0.5, -0.5],
            side.clone(),
        );
        frag.cell(
            centre.backup[s].clone(),
            "DN:backup",
            "dn",
            [-0.05, y, -0.65],
            side.clone(),
        );
        frag.cell(
            centre.approach[s].clone(),
            "DN:approach",
            "dn",
            [-0.02, y, -0.62],
            side,
        );
        for (hub, cell) in [
            (INSECT_STEER, &centre.steer[s]),
            (INSECT_ESCAPE, &centre.escape[s]),
            (INSECT_BACKUP, &centre.backup[s]),
            (INSECT_APPROACH, &centre.approach[s]),
        ] {
            frag.hub_add(
                hub,
                HubPort {
                    cell: cell.clone(),
                    az_deg: None,
                    el_deg: None,
                    side: Some(sides[s].into()),
                },
            );
        }
    }
    for s in 0..2 {
        for t in 0..2 {
            // Backing and forward walking exclude each other (Bidaye 2014,
            // 2020); the giant fibre drives backing and halts approach.
            frag.connect(
                &centre.backup[s],
                &centre.approach[t],
                w_drive_hz(-12.0, 1.0, 60.0),
            );
            frag.connect(
                &centre.approach[s],
                &centre.backup[t],
                w_drive_hz(-6.0, 1.0, 60.0),
            );
            frag.connect(
                &centre.escape[s],
                &centre.backup[t],
                w_drive_hz(14.0, 1.0, 60.0),
            );
            frag.connect(
                &centre.escape[s],
                &centre.approach[t],
                w_drive_hz(-14.0, 1.0, 60.0),
            );
        }
        // Turning commands of the two sides compete.
        frag.connect(
            &centre.steer[s],
            &centre.steer[1 - s],
            w_drive_hz(-4.0, 1.0, 60.0),
        );
    }
    centre
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fragment::Fragment;

    #[test]
    fn sc_has_map_fixation_and_gaze() {
        let mut f = Fragment::new();
        let h = primate_sc(
            &mut f,
            ((-28.0, 28.0), (-60.0, 20.0)),
            (0.0, -1.2),
            &["HeadYaw".into(), "HeadPitch".into()],
            [239.0, 68.0],
            60.0,
            PathwayDepth::Standard,
        );
        f.validate().unwrap();
        assert!(f.hub(SC_DEEP).len() > 40, "{}", f.hub(SC_DEEP).len());
        assert!(!f.hub(SC_FIX).is_empty());
        assert_eq!(h.integrator[LEFT].len(), 8);
        // A left site excites the left generator more than a near-left one.
        let far = f
            .hub(SC_DEEP)
            .iter()
            .max_by(|a, b| a.az_deg.partial_cmp(&b.az_deg).unwrap())
            .unwrap()
            .clone();
        assert!(f.syn_weight(&far.cell, &h.ebn[LEFT]).unwrap() > 0.0);
        assert!(f.syn_weight(&far.cell, &h.ebn[RIGHT]).is_none());
        assert!(
            f.motor_edges()
                .any(|(c, o, w)| c == h.integrator[LEFT][0] && o == "HeadYaw" && w > 0.0)
        );
        // Other senses can project to the deep map.
        let mut g = f.clone();
        g.ty("AUD:ic", spiking("RS", 0.0));
        g.cell("aud.ic.space.0000", "AUD:ic", "ic", [0.0; 3], Map::new());
        let n = project_to_sc(
            &mut g,
            &[("aud.ic.space.0000".into(), 20.0, 0.0)],
            SC_DEEP,
            6.0,
            5.0,
            60.0,
        );
        assert!(n > 0);
    }

    #[test]
    fn insect_centre_is_idempotent() {
        let mut f = Fragment::new();
        let a = insect_centre(&mut f);
        let n = f.cells.len();
        let b = insect_centre(&mut f);
        assert_eq!(n, f.cells.len());
        assert_eq!(a.steer, b.steer);
        assert_eq!(f.hub(INSECT_APPROACH).len(), 2);
        f.validate().unwrap();
    }
}
