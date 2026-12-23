// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Motor neuron -> muscle -> body joint table of the DrosophilaMelanogaster
//! body (aarnn_rust `docs/execplans/biomimetic-drosophila.md`, M2/M1c/M4).
//!
//! Each motor neuron (MN) is identified in its connectome and mapped by its
//! peripheral target (BANC `peripheral_target_type`; for the male CNS the
//! MANC cell type names the muscle; where BANC's target and its curated
//! `manc_cell_type` disagree on both sides the MANC type wins, see
//! `resolve_target` and `consensus_keys`) to
//! the muscle it innervates, that
//! muscle's anatomical action, the body DOFs it acts on and the
//! musculoskeletal-model unit(s) that give its moment arms where the model
//! covers the muscle (Ozdil et al. 2026; `body_spec.json` `muscles`).
//! Flight MNs map to the flight muscle classes of `fly_wings.hpp`, proboscis
//! and pharynx MNs to the classes of `fly_proboscis.hpp`.
//!
//! Sources: Soler et al. 2004 (adult leg muscles; Development 131:6041);
//! Azevedo et al. 2024 Nature (FANC leg MNs, Suppl. Table 1); Cheong et al.
//! 2024 eLife (MANC MN annotations); Miller 1950 (thoracic musculature);
//! McKellar et al. 2020 eLife (proboscis); Strausfeld & Seyan 1985 /
//! Strausfeld et al. 1987 (neck MNs); Lindsay et al. 2017 Curr Biol (wing
//! steering). Where an action or direction is not established the row says
//! so in `confidence` and the controller must not guess (D15: no tone, no
//! invented drive).

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::dataset::Neuron;

/// One output MN, resolved.
#[derive(Debug, Clone, Serialize, Default)]
pub struct MnMap {
    /// `leg_muscle`, `wing`, `neck`, `proboscis`, `abdomen`, `crop`, or
    /// `none` (the body has no such effector).
    pub effector: String,
    /// Leg prefix (`lf` .. `rh`) for leg MNs.
    pub leg: String,
    /// Canonical peripheral target (BANC spelling).
    pub target: String,
    /// Anatomical action.
    pub action: String,
    /// Body DOFs acted on (motor names in body_spec.json, leg prefix applied).
    pub dofs: Vec<String>,
    /// Musculoskeletal-model units (front-leg geometry, D19) or empty.
    pub model_units: Vec<String>,
    /// Flight or proboscis class name for the controller's class tables.
    pub class: String,
    pub confidence: String,
    pub source: String,
    /// Side of the muscle (`left`, `right`) or empty when unresolved. The
    /// muscle lies on the side of the MN's peripheral nerve, which is not
    /// always the soma's side (DLM5, PSI, some neck and abdominal MNs).
    pub side: String,
    /// How `side` was resolved (exit nerve, BANC type laterality) or why not.
    pub side_basis: String,
    /// Which annotation named `target`: `peripheral_target`,
    /// `manc_cell_type`, `cell_type`, `cross_reference` or empty (none).
    pub target_basis: String,
    /// Set when the release's peripheral target and its MANC cell type name
    /// different muscles (BANC): both columns, the muscle chosen, the rule
    /// that decided and why.
    pub target_conflict: Option<TargetConflict>,
}

/// An MN whose BANC `peripheral_target_type` and `manc_cell_type` disagree.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct TargetConflict {
    /// BANC `peripheral_target_type`, as annotated.
    pub peripheral_target: String,
    /// BANC `manc_cell_type`, as annotated (`auto:` = automated match).
    pub manc_cell_type: String,
    /// The muscle the MANC type names (`manc_type_target`).
    pub manc_target: String,
    /// The muscle used.
    pub chosen: String,
    /// The rule that decided: `bilateral_consensus` (MANC chosen),
    /// `one_sided` or `automated_match` (BANC kept).
    pub rule: String,
    pub reason: String,
}

/// How a disagreement between BANC's peripheral target and a curated MANC
/// MN type is settled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MancRule {
    /// Keep BANC's target (the default, and every one-sided disagreement).
    KeepBanc,
    /// Use the MANC type's muscle: the importer's second pass found the same
    /// disagreement on both sides (`consensus_keys`).
    Consensus,
}

/// Why the MANC type wins when the disagreement is found on both sides.
pub const MANC_CONSENSUS: &str = "manc_cell_type preferred: the same (BANC target, \
    neuromere) -> MANC target disagreement is found on both the left and the right side; leg \
    MN complements are bilaterally symmetric, so a two-sided disagreement is systematic, not \
    an error in matching neurons between datasets (MANC MN types: Cheong et al. 2026 eLife \
    13, PMID 42474298, doi:10.7554/eLife.96084)";

/// Why BANC's target is kept when the disagreement is on one side only.
pub const BANC_ONE_SIDED: &str = "peripheral_target kept: the disagreement is found on one \
    side only; leg MN complements are bilaterally symmetric, so it is likelier an error in \
    matching neurons between datasets than in BANC's muscle annotation";

/// Why an automated MANC match does not override the peripheral target.
pub const MANC_AUTO_KEPT: &str = "peripheral_target kept: the manc_cell_type is an \
    automated match (auto:), not a curated MANC identity";

/// The MN's muscle and which annotation named it. BANC's
/// `peripheral_target_type` is used unless `rule` is `Consensus` and a
/// curated MANC MN type (BANC `manc_cell_type`) names another muscle; an
/// automated match (`auto:` prefix, often an interneuron type) never
/// overrides it. Without a peripheral target (male CNS) the MANC type
/// (`mancType`) names the muscle, then the cell type, then the cross
/// reference.
fn resolve_target(
    n: &Neuron,
    xref_target: Option<&str>,
    rule: MancRule,
) -> (Option<String>, &'static str, Option<TargetConflict>) {
    let manc = n.manc_type.as_deref().map(str::trim).unwrap_or("");
    let auto = manc.strip_prefix("auto:").map(str::trim);
    let curated = if auto.is_some() {
        None
    } else {
        manc_type_target(manc)
    };
    if let Some(pt) = n
        .peripheral_target
        .as_deref()
        .filter(|t| !t.trim().is_empty())
    {
        let conflict = |manc_target: &str, chosen: &str, rule: &str, reason: &str| TargetConflict {
            peripheral_target: pt.into(),
            manc_cell_type: manc.into(),
            manc_target: manc_target.into(),
            chosen: chosen.into(),
            rule: rule.into(),
            reason: reason.into(),
        };
        if let Some(mt) = curated.filter(|mt| *mt != pt.trim()) {
            return match rule {
                MancRule::Consensus => (
                    Some(mt.into()),
                    "manc_cell_type",
                    Some(conflict(mt, mt, "bilateral_consensus", MANC_CONSENSUS)),
                ),
                MancRule::KeepBanc => (
                    Some(pt.into()),
                    "peripheral_target",
                    Some(conflict(mt, pt, "one_sided", BANC_ONE_SIDED)),
                ),
            };
        }
        let kept = auto
            .and_then(manc_type_target)
            .filter(|mt| *mt != pt.trim())
            .map(|mt| conflict(mt, pt, "automated_match", MANC_AUTO_KEPT));
        return (Some(pt.into()), "peripheral_target", kept);
    }
    if let Some(mt) = curated {
        return (Some(mt.into()), "manc_cell_type", None);
    }
    if let Some(ct) = n.cell_type.as_deref().and_then(manc_type_target) {
        return (Some(ct.into()), "cell_type", None);
    }
    match xref_target {
        Some(x) => (Some(x.into()), "cross_reference", None),
        None => (None, "", None),
    }
}

/// The key of a curated one-sided conflict: (BANC target, neuromere, MANC
/// target). None for any other MN or an MN without a leg.
pub fn consensus_key(m: &MnMap) -> Option<(String, &'static str, String)> {
    let c = m
        .target_conflict
        .as_ref()
        .filter(|c| c.rule == "one_sided")?;
    let neuromere = match m.leg.as_bytes().get(1) {
        Some(b'f') => "T1",
        Some(b'm') => "T2",
        Some(b'h') => "T3",
        _ => return None,
    };
    Some((
        c.peripheral_target.clone(),
        neuromere,
        c.manc_target.clone(),
    ))
}

/// The importer's second pass: the conflict keys found on both the left
/// and the right side. Their MNs are mapped again with `MancRule::Consensus`.
pub fn consensus_keys(maps: &[MnMap]) -> HashSet<(String, &'static str, String)> {
    let mut sides: HashMap<(String, &'static str, String), (bool, bool)> = HashMap::new();
    for m in maps {
        if let Some(k) = consensus_key(m) {
            let e = sides.entry(k).or_default();
            match m.leg.as_bytes().first() {
                Some(b'l') => e.0 = true,
                Some(b'r') => e.1 = true,
                _ => {}
            }
        }
    }
    sides
        .into_iter()
        .filter(|(_, (l, r))| *l && *r)
        .map(|(k, _)| k)
        .collect()
}

/// Muscle side of an MN and how it was found.
#[derive(Debug, Clone, Default)]
pub struct MuscleSide {
    /// `left`, `right` or None (unresolved).
    pub side: Option<&'static str>,
    pub basis: String,
}

/// Side of a peripheral nerve named `left_...` / `right_...` (BANC `nerve`).
pub fn nerve_side(nerve: Option<&str>) -> Option<&'static str> {
    let n = nerve?;
    if n.starts_with("left_") {
        Some("left")
    } else if n.starts_with("right_") {
        Some("right")
    } else {
        None
    }
}

fn canonical_side(side: &str) -> Option<&'static str> {
    match side {
        "left" => Some("left"),
        "right" => Some("right"),
        _ => None,
    }
}

fn opposite(side: &str) -> Option<&'static str> {
    match side {
        "left" => Some("right"),
        "right" => Some("left"),
        _ => None,
    }
}

/// Muscle side from the soma side and a type's laterality in BANC, as
/// counts of BANC MNs of the type whose exit nerve is on the soma's side
/// (`same`) or the other side (`opposite`). Only a type whose every sided
/// BANC member agrees is used; anything else stays unresolved.
pub fn side_from_laterality(
    soma: Option<&str>,
    same: u32,
    opposite_n: u32,
    key: &str,
) -> MuscleSide {
    let Some(soma) = soma.filter(|s| *s == "left" || *s == "right") else {
        return MuscleSide {
            side: None,
            basis: format!("unresolved: no soma side (BANC type {key})"),
        };
    };
    if same > 0 && opposite_n == 0 {
        MuscleSide {
            side: canonical_side(soma),
            basis: format!("BANC type {key}: exit nerve on the soma side in all {same}"),
        }
    } else if opposite_n > 0 && same == 0 {
        MuscleSide {
            side: opposite(soma),
            basis: format!("BANC type {key}: exit nerve opposite the soma in all {opposite_n}"),
        }
    } else {
        MuscleSide {
            side: None,
            basis: format!(
                "unresolved: BANC type {key} mixed ({same} same side, {opposite_n} opposite)"
            ),
        }
    }
}

fn leg_prefix(effector: &str, side: Option<&str>) -> Option<&'static str> {
    let right = match side {
        Some("left") => false,
        Some("right") => true,
        _ => return None,
    };
    Some(match (effector, right) {
        ("front_leg", false) => "lf",
        ("middle_leg", false) => "lm",
        ("hind_leg", false) => "lh",
        ("front_leg", true) => "rf",
        ("middle_leg", true) => "rm",
        ("hind_leg", true) => "rh",
        _ => return None,
    })
}

/// MANC / male CNS leg MN type -> BANC peripheral target.
pub fn manc_type_target(t: &str) -> Option<&'static str> {
    let t = t.trim();
    Some(match t {
        "Ti extensor MN" => "tibia_extensor_muscle",
        "Ti flexor MN" => "tibia_flexor_muscle",
        "Acc. ti flexor MN" => "accessory_tibia_flexor_muscle",
        "Tr extensor MN" => "trochanter_extensor_muscle",
        "Tr flexor MN" => "trochanter_flexor_muscle",
        "Acc. tr flexor MN" => "accessory_trochanter_flexor_muscle",
        "Sternotrochanter MN" => "sternotrochanter_extensor_muscle",
        "Tergotr. MN" | "TTMn" | "STTMm" => "tergotrochanter_extensor_muscle",
        "Fe reductor MN" => "femur_reductor_muscle",
        "ltm MN" | "ltm1-tibia MN" | "ltm2-femur MN" => "long_tendon_muscle",
        "Ta depressor MN" => "tarsus_depressor_muscle",
        "Ta levator MN" => "tarsus_levator_muscle",
        "Sternal adductor MN" => "sternal_adductor_muscle",
        "Sternal anterior rotator MN" => "sternal_anterior_rotator_muscle",
        "Sternal posterior rotator MN" => "sternal_posterior_rotator_muscle",
        "Pleural remotor/abductor MN" => "pleural_remotor_and_abductor_muscle",
        "Tergopleural/Pleural promotor MN" => "tergopleural_promotor_muscle",
        _ => return None,
    })
}

/// A leg muscle row: (target, action, DOF suffixes, model units, confidence, source).
type LegRow = (
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
    &'static str,
    &'static str,
);

const LEG: &[LegRow] = &[
    (
        "tibia_extensor_muscle",
        "FTi extension",
        &["fti"],
        &["LFTibia_extensor_93932"],
        "high",
        "Soler 2004; Azevedo 2024 (FETi/SETi); M2 probe",
    ),
    (
        "tibia_flexor_muscle",
        "FTi flexion",
        &["fti"],
        &["LFTibia_flex_93434"],
        "high",
        "Soler 2004; Azevedo 2024",
    ),
    (
        "accessory_tibia_flexor_muscle",
        "FTi flexion (accessory flexor, distal femur)",
        &["fti"],
        &["LFTibia_flex_93434"],
        "medium (shares the flexor unit's geometry)",
        "Soler 2004; Azevedo 2024",
    ),
    (
        "trochanter_extensor_muscle",
        "CTr extension (femur depression)",
        &["ctr_pitch", "ctr_roll"],
        &["LFF_trochanter_extensor"],
        "high",
        "Soler 2004; M2 probe",
    ),
    (
        "sternotrochanter_extensor_muscle",
        "CTr extension (femur depression)",
        &["ctr_pitch", "ctr_roll"],
        &[
            "LFF_sterno-tergo-trochanter_extensor_a",
            "LFF_sterno-tergo-trochanter_extensor_b",
        ],
        "high",
        "Miller 1950; M2 probe",
    ),
    (
        "tergotrochanter_extensor_muscle",
        "CTr extension (tergotrochanter; T2: the jump muscle TTM)",
        &["ctr_pitch", "ctr_roll"],
        &[
            "LFF_sterno-tergo-trochanter_extensor_a",
            "LFF_sterno-tergo-trochanter_extensor_b",
        ],
        "medium (front-leg geometry; no T2 musculoskeletal data, D19)",
        "Miller 1950; King & Wyman 1980 (TTM)",
    ),
    (
        "trochanter_flexor_muscle",
        "CTr flexion (femur levation)",
        &["ctr_pitch", "ctr_roll"],
        &["LFF_trochanter_flexor_a", "LFF_trochanter_flexor_b"],
        "high",
        "Soler 2004",
    ),
    (
        "accessory_trochanter_flexor_muscle",
        "CTr flexion (femur levation)",
        &["ctr_pitch", "ctr_roll"],
        &["LFF_accesory_trochanter_flexor"],
        "high",
        "Soler 2004",
    ),
    (
        "femur_reductor_muscle",
        "trochanter-femur reduction (femur rotation about its long axis)",
        &["ctr_roll"],
        &[],
        "medium (no model unit; direction by anatomy, sign set in the controller table)",
        "Soler 2004 (reductor femoris); Azevedo 2024",
    ),
    (
        "sternal_anterior_rotator_muscle",
        "ThC anterior rotation",
        &["thc_yaw", "thc_pitch", "thc_roll"],
        &["LFC_sternal_anterior_rotator"],
        "medium (M2: mostly ThC yaw, coxa tip medial)",
        "Miller 1950 (31); M2 probe",
    ),
    (
        "sternal_posterior_rotator_muscle",
        "ThC posterior rotation",
        &["thc_yaw", "thc_pitch", "thc_roll"],
        &["LFC_sternal_posterior_rotator"],
        "medium-high",
        "Miller 1950",
    ),
    (
        "sternal_adductor_muscle",
        "ThC adduction",
        &["thc_yaw", "thc_pitch", "thc_roll"],
        &["LFC_sternal_adductor"],
        "medium-high",
        "Miller 1950",
    ),
    (
        "tergopleural_promotor_muscle",
        "ThC promotion",
        &["thc_pitch", "thc_yaw"],
        &[
            "LFC_tergopleural_promotor_a",
            "LFC_tergopleural_promotor_b",
            "LFC_pleural_promotor",
        ],
        "medium-high (MANC lumps tergopleural and pleural promotors)",
        "Miller 1950; Cheong 2024",
    ),
    (
        "pleural_remotor_and_abductor_muscle",
        "ThC remotion and abduction",
        &["thc_pitch", "thc_yaw"],
        &["LFC_pleural_remotor_and_abductor"],
        "high",
        "Miller 1950 (29); M2 probe",
    ),
    (
        "tarsus_depressor_muscle",
        "TiTa depression (tarsus flexion)",
        &["tita"],
        &[],
        "medium (no model unit; direction by anatomy)",
        "Soler 2004",
    ),
    (
        "tarsus_levator_muscle",
        "TiTa levation (tarsus extension)",
        &["tita"],
        &[],
        "medium (no model unit; direction by anatomy)",
        "Soler 2004",
    ),
    (
        "long_tendon_muscle",
        "claw flexion and tarsal depression (long tendon to the unguis)",
        &["tita"],
        &[],
        "medium-low (claws are not jointed in the body; acts on TiTa)",
        "Soler 2004; Radnikow & Bassemir 1998",
    ),
];

/// Flight muscle class of a wing MN, by peripheral target or type token.
fn flight_class(target: Option<&str>, cell_type: Option<&str>) -> Option<&'static str> {
    let from_target = |t: &str| -> Option<&'static str> {
        Some(match t {
            "dorsal_longitudinal_muscle" => "DLM",
            "dorsoventral_muscle" => "DVM",
            "b1_muscle" => "b1",
            "b2_muscle" => "b2",
            "b3_muscle" => "b3",
            "i1_muscle" => "i1",
            "i2_muscle" => "i2",
            "iii1_muscle" => "iii1",
            "iii3_muscle" => "iii3",
            "iii4_muscle" => "iii4",
            "iv1_muscle" => "hg1",
            "iv2_muscle" => "hg2",
            "iv3_muscle" => "hg3",
            "iv4_muscle" => "hg4",
            "ps1_muscle" | "pleurosternal_muscle" => "ps1",
            "ps2_muscle" => "ps2",
            "tp1_muscle" => "tp1",
            "tp2_muscle" | "tpn_muscle" => "tp2",
            _ => return None,
        })
    };
    if let Some(c) = target.and_then(from_target) {
        return Some(c);
    }
    let t = cell_type?;
    let first = t.split([' ', ',']).next().unwrap_or("");
    Some(match first {
        "DLM1-4" | "DLMn" => "DLM",
        "DVM1a-c" | "DVM2a-b" | "DVM3a-b" | "DVMn" => "DVM",
        "b1" => "b1",
        "b2" => "b2",
        "b3" => "b3",
        "i1" => "i1",
        "i2" => "i2",
        "iii1" => "iii1",
        "iii3" => "iii3",
        "iii4" => "iii4",
        "hg1" => "hg1",
        "hg2" => "hg2",
        "hg3" => "hg3",
        "hg4" => "hg4",
        "ps1" | "PS1" | "PSn_u" | "MNwm36" => "ps1",
        "ps2" => "ps2",
        "tp1" => "tp1",
        "tp2" | "tpn" => "tp2",
        _ => return None,
    })
}

/// Proboscis / pharynx class by BANC cell type (McKellar names).
pub fn proboscis_class(cell_type: &str) -> Option<&'static str> {
    let t = cell_type.trim();
    Some(match t {
        "MN1" => "MN1",
        "MN2Da" | "MN2Db" | "MN2D" => "MN2D",
        "MN2V" => "MN2V",
        "MN3L" | "MN3M" | "MN3" => "MN3",
        "MN4a" | "MN4b" | "MN4" => "MN4",
        "MN5" => "MN5",
        "MN6" => "MN6",
        "MN7" => "MN7",
        "MN8" => "MN8",
        "MN9" => "MN9",
        "MN10" => "MN10",
        "MN11D" => "MN11D",
        "MN11V" => "MN11V",
        "MN12D" => "MN12D",
        "MN12V" => "MN12V",
        "MN13" => "MN13",
        "MNx01" | "MNx02" | "MNx03" | "MNx04" | "MNx05" => "MNx",
        "CEM" => "CEM",
        _ => return None,
    })
}

fn proboscis_dofs(class: &str) -> (&'static [&'static str], &'static str) {
    match class {
        "MN1" => (
            &["rostrum_pitch", "haustellum_pitch"],
            "rostrum retraction, haustellum flexion",
        ),
        "MN2D" | "MN2V" => (&["rostrum_pitch"], "rostrum retraction"),
        "MN3" => (&["haustellum_pitch"], "haustellum flexion"),
        "MN4" => (
            &["haustellum_pitch", "haustellum_yaw"],
            "haustellum extension",
        ),
        "MN6" => (&["labellum_pitch"], "labellar extension"),
        "MN7" => (
            &["labellum_l_open", "labellum_r_open"],
            "labellar abduction (own lobe)",
        ),
        "MN9" => (
            &["rostrum_pitch", "haustellum_pitch"],
            "rostrum protraction (PER), haustellum extension",
        ),
        "MN11D" | "MN11V" | "MN12D" | "MN12V" => (&[], "cibarial pump (body model, M3b)"),
        "MN13" => (&[], "salivary valve (body model)"),
        "CEM" => (&[], "crop entry (body model)"),
        _ => (&[], "pharyngeal or labellar, no positioning action"),
    }
}

/// Resolve an MN. `xref_target`/`xref_type` come from the other release
/// when the MN's own release lacks the muscle (male CNS proboscis MNs).
/// BANC's peripheral target is kept where a curated MANC type disagrees;
/// the importer maps those MNs again with `map_mn_rule` when the
/// disagreement is bilateral (`consensus_keys`).
pub fn map_mn(
    n: &Neuron,
    xref_target: Option<&str>,
    xref_type: Option<&str>,
    side: &MuscleSide,
) -> MnMap {
    map_mn_rule(n, xref_target, xref_type, side, MancRule::KeepBanc)
}

/// `map_mn` with the rule for a BANC target / MANC type disagreement.
pub fn map_mn_rule(
    n: &Neuron,
    xref_target: Option<&str>,
    xref_type: Option<&str>,
    side: &MuscleSide,
    rule: MancRule,
) -> MnMap {
    let effector = n.body_part_effector.as_deref().unwrap_or("");
    let (target, target_basis, target_conflict) = resolve_target(n, xref_target, rule);
    let mut m = MnMap {
        target: target.clone().unwrap_or_default(),
        side: side.side.unwrap_or_default().into(),
        side_basis: side.basis.clone(),
        target_basis: target_basis.into(),
        target_conflict,
        ..Default::default()
    };
    let unresolved_side = "unresolved: muscle side".to_string();
    match effector {
        "front_leg" | "middle_leg" | "hind_leg" => {
            // Without the muscle's side the MN stays in the network but
            // drives no joint until its side is resolved.
            let leg = leg_prefix(effector, side.side);
            m.leg = leg.unwrap_or_default().into();
            if let Some(row) = target
                .as_deref()
                .and_then(|t| LEG.iter().find(|r| r.0 == t))
            {
                m.effector = "leg_muscle".into();
                m.action = row.1.into();
                m.model_units = row.3.iter().map(|s| s.to_string()).collect();
                m.source = row.5.into();
                if let Some(leg) = leg {
                    m.dofs = row.2.iter().map(|d| format!("{leg}_{d}")).collect();
                    m.confidence = row.4.into();
                } else {
                    m.confidence = unresolved_side.clone();
                }
            } else {
                m.effector = "leg_muscle".into();
                m.action = "unknown leg muscle".into();
                m.confidence = "unresolved: muscle not annotated".into();
            }
        }
        "wing" if [n.cell_type.as_deref(), n.manc_type.as_deref()].contains(&Some("PSI")) => {
            // The peripherally synapsing interneuron of the giant-fibre
            // pathway leaves through the PDMN but synapses onto the DLM
            // motor neurons' axons, not onto a muscle (King & Wyman 1980;
            // Tanouye & Wyman 1980). It is an interneuron, not an output.
            m.effector = "none".into();
            m.action =
                "PSI: peripherally synapsing interneuron (onto DLMn axons), no muscle".into();
        }
        "wing" => {
            if let Some(c) = flight_class(target.as_deref(), n.cell_type.as_deref()) {
                m.effector = "wing".into();
                m.class = c.into();
                m.action = format!("flight muscle {c}");
                m.source = "Lindsay 2017; Gordon & Dickinson 2006; M2".into();
                let wing = match side.side {
                    Some("left") => Some("lw"),
                    Some("right") => Some("rw"),
                    _ => None,
                };
                if let Some(wing) = wing {
                    m.dofs = ["stroke", "deviation", "pitch"]
                        .iter()
                        .map(|d| format!("{wing}_{d}"))
                        .collect();
                    m.confidence = "class table (fly_wings.hpp)".into();
                } else {
                    m.confidence = unresolved_side.clone();
                }
            } else if target.as_deref() == Some("tergotrochanter_extensor_muscle") {
                // TTMn / STTMm sit with the wing MNs in MANC but drive the
                // mesothoracic leg's jump muscle.
                let row = LEG
                    .iter()
                    .find(|r| r.0 == "tergotrochanter_extensor_muscle")
                    .expect("row");
                m.effector = "leg_muscle".into();
                m.action = row.1.into();
                m.model_units = row.3.iter().map(|s| s.to_string()).collect();
                m.source = row.5.into();
                if let Some(leg) = leg_prefix("middle_leg", side.side) {
                    m.leg = leg.into();
                    m.dofs = row.2.iter().map(|d| format!("{leg}_{d}")).collect();
                    m.confidence = "medium (TTM: jump muscle on the T2 leg)".into();
                } else {
                    m.confidence = unresolved_side.clone();
                }
            } else {
                m.effector = "wing".into();
                m.action = "wing muscle, class unknown".into();
                m.confidence = "unresolved: flight class not annotated".into();
            }
        }
        "neck" => {
            m.effector = "neck".into();
            m.action = format!("neck muscle {}", m.target);
            m.dofs = vec!["neck_yaw".into(), "neck_pitch".into(), "neck_roll".into()];
            m.confidence =
                "unresolved per muscle: head yaw/pitch/roll action from Strausfeld et al. 1987 to be tabled".into();
            m.source = "Strausfeld & Seyan 1985; Strausfeld et al. 1987".into();
        }
        "proboscis" | "pharynx" | "crop" | "salivary_gland" => {
            let ty = n
                .cell_type
                .as_deref()
                .and_then(proboscis_class)
                .or_else(|| xref_type.and_then(proboscis_class));
            m.effector = "proboscis".into();
            if let Some(c) = ty {
                let (dofs, action) = proboscis_dofs(c);
                m.class = c.into();
                m.action = action.into();
                m.dofs = dofs.iter().map(|s| s.to_string()).collect();
                m.confidence = "class table (fly_proboscis.hpp)".into();
                m.source = "McKellar 2020; Schwarz 2017; M1c probe".into();
            } else {
                m.action = "proboscis or pharynx MN, class unknown".into();
                m.confidence = "unresolved: class not annotated".into();
            }
        }
        "abdomen" => {
            m.effector = "abdomen".into();
            m.action = "abdominal body-wall muscle".into();
            m.dofs = vec!["abdomen_pitch".into()];
            m.confidence =
                "unresolved: dorsal (raise) or ventral (lower) muscle not annotated".into();
            m.source = "BANC body_part_effector".into();
        }
        _ => {
            m.effector = "none".into();
            m.action = format!("no {effector} effector in the body");
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sided(side: &str) -> MuscleSide {
        MuscleSide {
            side: canonical_side(side),
            basis: "test".into(),
        }
    }

    fn mn(effector: &str, side: &str, target: Option<&str>, ty: &str) -> Neuron {
        Neuron {
            super_class: "motor".into(),
            body_part_effector: Some(effector.into()),
            side: Some(side.into()),
            peripheral_target: target.map(String::from),
            cell_type: Some(ty.into()),
            ..Default::default()
        }
    }

    #[test]
    fn leg_mn_maps_to_its_side_and_joint() {
        let m = map_mn(
            &mn(
                "front_leg",
                "left",
                Some("tibia_extensor_muscle"),
                "Ti extensor MN",
            ),
            None,
            None,
            &sided("left"),
        );
        assert_eq!(m.effector, "leg_muscle");
        assert_eq!(m.leg, "lf");
        assert_eq!(m.dofs, vec!["lf_fti".to_string()]);
        let r = map_mn(
            &mn(
                "hind_leg",
                "right",
                Some("tibia_extensor_muscle"),
                "Ti extensor MN",
            ),
            None,
            None,
            &sided("right"),
        );
        assert_eq!(r.dofs, vec!["rh_fti".to_string()]);
        // A leg MN without a muscle side stays a leg MN but drives no joint.
        let u = map_mn(
            &mn("front_leg", "", Some("tibia_extensor_muscle"), "x"),
            None,
            None,
            &MuscleSide::default(),
        );
        assert_eq!(u.effector, "leg_muscle");
        assert!(u.dofs.is_empty());
        assert_eq!(u.confidence, "unresolved: muscle side");
    }

    #[test]
    fn the_muscle_side_comes_from_the_nerve_not_the_soma() {
        assert_eq!(
            nerve_side(Some("right_posterior_dorsal_mesothoracic_nerve")),
            Some("right")
        );
        assert_eq!(nerve_side(Some("left_cervical_nerve")), Some("left"));
        assert_eq!(nerve_side(Some("abdominal_nerve_trunk")), None);
        assert_eq!(nerve_side(None), None);
        // A DLM5-like MN: soma left, nerve right -> right wing.
        let m = map_mn(
            &mn("wing", "left", Some("dorsal_longitudinal_muscle"), "DLM5"),
            None,
            None,
            &sided("right"),
        );
        assert_eq!(m.side, "right");
        assert!(m.dofs.iter().all(|d| d.starts_with("rw_")));
        // Laterality from BANC: all members contralateral, ipsilateral, mixed.
        assert_eq!(
            side_from_laterality(Some("left"), 0, 4, "t").side,
            Some("right")
        );
        assert_eq!(
            side_from_laterality(Some("left"), 3, 0, "t").side,
            Some("left")
        );
        assert_eq!(side_from_laterality(Some("left"), 3, 1, "t").side, None);
        assert_eq!(side_from_laterality(None, 3, 0, "t").side, None);
        // PSI synapses onto DLMn axons, not onto a muscle.
        let psi = map_mn(&mn("wing", "left", None, "PSI"), None, None, &sided("left"));
        assert_eq!(psi.effector, "none");
    }

    #[test]
    fn proboscis_classes_and_cross_reference() {
        assert_eq!(proboscis_class("MN9"), Some("MN9"));
        assert_eq!(proboscis_class("MN4b"), Some("MN4"));
        assert_eq!(proboscis_class("MNx03"), Some("MNx"));
        assert_eq!(proboscis_class("GNG133"), None);
        // A male CNS brain MN without its own muscle takes the BANC match.
        let m = map_mn(
            &mn("proboscis", "left", None, "GNG999"),
            Some("proboscis_m9_muscle"),
            Some("MN9"),
            &sided("left"),
        );
        assert_eq!(m.effector, "proboscis");
        assert_eq!(m.class, "MN9");
        assert!(m.dofs.contains(&"rostrum_pitch".to_string()));
    }

    #[test]
    fn manc_names_map_to_banc_targets() {
        assert_eq!(
            manc_type_target("Ti extensor MN"),
            Some("tibia_extensor_muscle")
        );
        assert_eq!(manc_type_target("no such MN"), None);
    }

    fn banc_mn(effector: &str, side: &str, target: &str, ty: &str, manc: &str) -> Neuron {
        Neuron {
            manc_type: Some(manc.into()),
            ..mn(effector, side, Some(target), ty)
        }
    }

    #[test]
    fn a_manc_type_wins_only_where_both_sides_disagree() {
        // Agreement: the peripheral target, no conflict.
        let a = map_mn(
            &banc_mn(
                "front_leg",
                "left",
                "tibia_extensor_muscle",
                "tibia_extensor",
                "Ti extensor MN",
            ),
            None,
            None,
            &sided("left"),
        );
        assert_eq!(a.target, "tibia_extensor_muscle");
        assert_eq!(a.target_basis, "peripheral_target");
        assert!(a.target_conflict.is_none());
        // One side only (BANC v888 rf tergotrochanter_extensor MNs matched to
        // "Ti extensor MN", while lf's are "Tergotr. MN"): BANC kept.
        let rf = banc_mn(
            "front_leg",
            "right",
            "tergotrochanter_extensor_muscle",
            "tergotrochanter_extensor",
            "Ti extensor MN",
        );
        let lf = banc_mn(
            "front_leg",
            "left",
            "tergotrochanter_extensor_muscle",
            "tergotrochanter_extensor",
            "Tergotr. MN",
        );
        let one = [
            map_mn(&rf, None, None, &sided("right")),
            map_mn(&lf, None, None, &sided("left")),
        ];
        assert_eq!(one[0].target, "tergotrochanter_extensor_muscle");
        let c = one[0].target_conflict.clone().expect("conflict recorded");
        assert_eq!(c.manc_cell_type, "Ti extensor MN");
        assert_eq!(c.manc_target, "tibia_extensor_muscle");
        assert_eq!(c.chosen, "tergotrochanter_extensor_muscle");
        assert_eq!(
            (c.rule.as_str(), c.reason.as_str()),
            ("one_sided", BANC_ONE_SIDED)
        );
        assert!(one[1].target_conflict.is_none());
        assert!(consensus_keys(&one).is_empty());
        // Both sides, same neuromere: the MANC type wins on the second pass.
        let lm = banc_mn(
            "middle_leg",
            "left",
            "femur_reductor_muscle",
            "femur_reductor",
            "Pleural remotor/abductor MN",
        );
        let rm = Neuron {
            side: Some("right".into()),
            ..lm.clone()
        };
        let lh = Neuron {
            body_part_effector: Some("hind_leg".into()),
            ..lm.clone()
        };
        let two = [
            map_mn(&lm, None, None, &sided("left")),
            map_mn(&rm, None, None, &sided("right")),
            map_mn(&lh, None, None, &sided("left")),
        ];
        let keys = consensus_keys(&two);
        assert_eq!(keys.len(), 1, "T2 both sides; T3 left only");
        assert!(keys.contains(&(
            "femur_reductor_muscle".to_string(),
            "T2",
            "pleural_remotor_and_abductor_muscle".to_string()
        )));
        assert!(!keys.contains(&consensus_key(&two[2]).expect("T3 key")));
        let x = map_mn_rule(&lm, None, None, &sided("left"), MancRule::Consensus);
        assert_eq!(x.target, "pleural_remotor_and_abductor_muscle");
        assert_eq!(x.target_basis, "manc_cell_type");
        let xc = x.target_conflict.expect("conflict recorded");
        assert_eq!(xc.peripheral_target, "femur_reductor_muscle");
        assert_eq!(
            (xc.rule.as_str(), xc.reason.as_str()),
            ("bilateral_consensus", MANC_CONSENSUS)
        );
        // An automated match (to an interneuron type, or to an MN type)
        // never overrides the peripheral target; the MN-type case is recorded.
        let i = map_mn_rule(
            &banc_mn(
                "middle_leg",
                "right",
                "femur_reductor_muscle",
                "femur_reductor",
                "auto:IN19A015",
            ),
            None,
            None,
            &sided("right"),
            MancRule::Consensus,
        );
        assert_eq!(i.target, "femur_reductor_muscle");
        assert!(i.target_conflict.is_none());
        let p = map_mn_rule(
            &banc_mn(
                "hind_leg",
                "right",
                "sternotrochanter_extensor_muscle",
                "sternotrochanter_extensor",
                "auto:Tergopleural/Pleural promotor MN",
            ),
            None,
            None,
            &sided("right"),
            MancRule::Consensus,
        );
        assert_eq!(p.target, "sternotrochanter_extensor_muscle");
        assert_eq!(p.target_basis, "peripheral_target");
        let pc = p
            .target_conflict
            .clone()
            .expect("automated disagreement recorded");
        assert_eq!(pc.chosen, "sternotrochanter_extensor_muscle");
        assert_eq!(
            (pc.rule.as_str(), pc.reason.as_str()),
            ("automated_match", MANC_AUTO_KEPT)
        );
        assert_eq!(consensus_key(&p), None);
        // A MANC type the table does not name (MNhl68) leaves the target alone.
        let u = map_mn(
            &banc_mn(
                "hind_leg",
                "left",
                "trochanter_flexor_muscle",
                "x",
                "MNhl68",
            ),
            None,
            None,
            &sided("left"),
        );
        assert_eq!(u.target, "trochanter_flexor_muscle");
        assert!(u.target_conflict.is_none());
        // Male CNS: no peripheral target, the MANC type names the muscle.
        let m = map_mn(
            &Neuron {
                manc_type: Some("Fe reductor MN".into()),
                ..mn("middle_leg", "left", None, "MNml29")
            },
            None,
            None,
            &sided("left"),
        );
        assert_eq!(m.target, "femur_reductor_muscle");
        assert_eq!(m.target_basis, "manc_cell_type");
        assert!(m.target_conflict.is_none());
    }

    #[test]
    fn a_female_middle_leg_pleural_remotor_moves_thc_yaw() {
        // BANC v888 rm MN 720575941513362252: cell type and peripheral target
        // femur_reductor, manc_cell_type "Pleural remotor/abductor MN", as are
        // lm's femur_reductor MNs (a bilateral disagreement). The MANC
        // identity gives the rm leg its pleural remotor/abductor, which acts
        // on ThC pitch and yaw (the female rm thc_yaw+ had no MN).
        let rm = banc_mn(
            "middle_leg",
            "right",
            "femur_reductor_muscle",
            "femur_reductor",
            "Pleural remotor/abductor MN",
        );
        let lm = Neuron {
            side: Some("left".into()),
            ..rm.clone()
        };
        let first = [
            map_mn(&rm, None, None, &sided("right")),
            map_mn(&lm, None, None, &sided("left")),
        ];
        assert_eq!(first[0].target, "femur_reductor_muscle");
        let key = consensus_key(&first[0]).expect("key");
        assert!(consensus_keys(&first).contains(&key));
        let r = map_mn_rule(&rm, None, None, &sided("right"), MancRule::Consensus);
        assert_eq!(r.target, "pleural_remotor_and_abductor_muscle");
        assert_eq!(r.leg, "rm");
        assert_eq!(
            r.dofs,
            vec!["rm_thc_pitch".to_string(), "rm_thc_yaw".into()]
        );
        assert_eq!(
            r.model_units,
            vec!["LFC_pleural_remotor_and_abductor".to_string()]
        );
        assert_eq!(
            r.target_conflict.map(|c| c.peripheral_target),
            Some("femur_reductor_muscle".into())
        );
    }
}
