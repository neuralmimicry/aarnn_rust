// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! drosophila-body: generates the Webots `DrosophilaMelanogaster` PROTO, its meshes and
//! textures from the NeuroMechFly v2 assets (flygym, Apache-2.0).
//!
//! The asset checkout is read as data only. Usage:
//!
//! ```text
//! drosophila-body --assets <flygym checkout> --repo <aarnn_rust root>
//!                 [--scale 8] [--mass-rule l3|l2] [--proto-name NAME]
//!                 [--proto-out FILE] [--proto-only] [--tethered] [--report]
//!                 [--hinge-pairs] [--sex female|male|both]
//! ```
//!
//! Physical 2-DOF joints are `Hinge2Joint`s by default (D57: the fleet's Webots fork has the
//! axis-2 stop fix, cyberbotics/webots#7191, since nm-r2027a-acoustics-2). `--hinge-pairs`
//! writes the D18 hinge pairs instead, for an engine without the fix (rollback).
//!
//! A full run writes both sexes (D30): `DrosophilaMelanogaster.proto` with
//! `body_spec.json`, and `DrosophilaMelanogasterMale.proto` with `body_spec_male.json`,
//! sharing every mesh and texture except the files suffixed `_male`.

mod fly;
mod math;
mod mesh;
mod mjcf;
mod mjcf_out;
mod muscle;
mod proto;
mod texture;

use fly::{Geom, Joint, Part, Sex};
use math::*;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const MESH_SUBDIR: &str = "meshes/drosophila_melanogaster";

struct Args {
    assets: PathBuf,
    repo: PathBuf,
    scale: f64,
    mass_exp: f64,
    proto_name: String,
    proto_out: Option<PathBuf>,
    proto_only: bool,
    tethered: bool,
    report: bool,
    /// Physical 2-DOF joints as Hinge2Joint (default, D57): needs a Webots with the axis-2
    /// stop fix (cyberbotics/webots#7191, nm-r2027a-acoustics-2 or later). `--hinge-pairs`
    /// turns it off (D18 hinge pairs through light links).
    physical_hinge2: bool,
    /// Body variants to write: both for a full run, the female alone with --proto-only.
    sexes: Vec<Sex>,
    /// Also write the MuJoCo MJCF of each variant into this directory (mjcf_out.rs).
    mjcf_out: Option<PathBuf>,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        assets: PathBuf::new(),
        repo: PathBuf::from("."),
        scale: 8.0,
        mass_exp: 3.0,
        proto_name: "DrosophilaMelanogaster".into(),
        proto_out: None,
        proto_only: false,
        tethered: false,
        report: false,
        physical_hinge2: true,
        sexes: Vec::new(),
        mjcf_out: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(k) = it.next() {
        let mut val = || it.next().ok_or(format!("{k} needs a value"));
        match k.as_str() {
            "--assets" => a.assets = PathBuf::from(val()?),
            "--repo" => a.repo = PathBuf::from(val()?),
            "--scale" => a.scale = val()?.parse().map_err(|e| format!("--scale: {e}"))?,
            "--mass-rule" => {
                a.mass_exp = match val()?.as_str() {
                    "l2" | "L2" => 2.0,
                    "l3" | "L3" => 3.0,
                    o => return Err(format!("--mass-rule l2|l3, got {o}")),
                }
            }
            "--proto-name" => a.proto_name = val()?,
            "--proto-out" => a.proto_out = Some(PathBuf::from(val()?)),
            "--proto-only" => a.proto_only = true,
            "--tethered" => a.tethered = true,
            "--report" => a.report = true,
            // accepted for old command lines: it is the default now
            "--physical-hinge2" => a.physical_hinge2 = true,
            "--hinge-pairs" => a.physical_hinge2 = false,
            "--mjcf-out" => a.mjcf_out = Some(PathBuf::from(val()?)),
            "--sex" => {
                a.sexes = match val()?.as_str() {
                    "female" => vec![Sex::Female],
                    "male" => vec![Sex::Male],
                    "both" => vec![Sex::Female, Sex::Male],
                    o => return Err(format!("--sex female|male|both, got {o}")),
                }
            }
            "-h" | "--help" => {
                return Err("usage: drosophila-body --assets DIR --repo DIR [--scale S] \
                     [--mass-rule l2|l3] [--proto-name N] [--proto-out FILE] [--proto-only] [--tethered] [--report] \
                     [--hinge-pairs] [--sex female|male|both] [--mjcf-out DIR]"
                    .into())
            }
            o => return Err(format!("unknown argument {o}")),
        }
    }
    if a.assets.as_os_str().is_empty() {
        return Err("--assets is required".into());
    }
    if a.tethered && !a.proto_only {
        return Err("--tethered writes a probe variant: use it with --proto-only".into());
    }
    if a.sexes.is_empty() {
        a.sexes = if a.proto_only {
            vec![Sex::Female]
        } else {
            vec![Sex::Female, Sex::Male]
        };
    }
    if a.proto_out.is_some() && a.sexes.len() > 1 {
        return Err("--proto-out names one file: choose one --sex".into());
    }
    Ok(a)
}

fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    };
    if let Err(e) = run(&args) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

const MIT_SIDECAR: &str = "SPDX-FileCopyrightText: masterkiga\nSPDX-License-Identifier: MIT\n";
const DERIVED_SIDECAR: &str = "SPDX-FileCopyrightText: 2023-2026 The NeuroMechFly v2 Authors\n\
SPDX-FileCopyrightText: masterkiga\nSPDX-License-Identifier: Apache-2.0\n";
const PROTO_SIDECAR: &str = "SPDX-FileCopyrightText: masterkiga\n\
SPDX-FileCopyrightText: 2023-2026 The NeuroMechFly v2 Authors\n\
SPDX-License-Identifier: MIT AND Apache-2.0\n";

fn write_with_sidecar(path: &Path, data: &[u8], sidecar: &str) -> io::Result<()> {
    fs::write(path, data)?;
    let mut lic = path.as_os_str().to_owned();
    lic.push(".license");
    fs::write(PathBuf::from(lic), sidecar)
}

fn run(args: &Args) -> io::Result<()> {
    let mut assets = fly::Assets::load(&args.assets)?;
    // stance: front and hind tarsal tips define the stance plane (the robot's horizontal);
    // the mid-leg femur-tibia angle is adjusted by a few degrees so the mid tips touch it too
    let tips_of = |root: &Part| -> Vec<(String, V3)> {
        let mut ps = Vec::new();
        root.walk(Pose::ident(), &mut ps);
        ps.iter()
            .flat_map(|(p, w)| {
                p.geoms.iter().filter_map(move |g| match g {
                    Geom::Sphere { c, r } => {
                        Some((p.name.clone(), sub(w.apply(*c), [0.0, 0.0, *r])))
                    }
                    _ => None,
                })
            })
            .collect()
    };
    let eval = |assets: &fly::Assets| -> io::Result<(Part, fly::Out, f64, f64)> {
        let mut out = fly::Out::default();
        let root = fly::build(assets, &mut out, Sex::Female)?;
        let t = tips_of(&root);
        let get = |n: &str| t.iter().find(|(k, _)| k == n).map(|x| x.1).unwrap();
        let (f, m, h) = (
            get("lf_tarsus_distal"),
            get("lm_tarsus_distal"),
            get("lh_tarsus_distal"),
        );
        let pitch = ((f[2] - h[2]) / (f[0] - h[0])).atan();
        let r = rot([0.0, 1.0, 0.0], pitch);
        let resid = mvec(&r, m)[2] - mvec(&r, h)[2];
        Ok((root, out, pitch, resid))
    };
    let key_l = "lm_trochanterfemur-lm_tibia-pitch".to_string();
    let n0 = *assets.neutral.get(&key_l).unwrap_or(&0.0);
    let (mut x0, mut x1) = (n0, n0 + 0.02);
    assets.neutral.insert(key_l.clone(), x0);
    let mut f0 = eval(&assets)?.3;
    for _ in 0..12 {
        assets.neutral.insert(key_l.clone(), x1);
        let f1 = eval(&assets)?.3;
        if f1.abs() < 1e-6 || (f1 - f0).abs() < 1e-12 {
            break;
        }
        let x2 = x1 - f1 * (x1 - x0) / (f1 - f0);
        x0 = x1;
        f0 = f1;
        x1 = x2;
    }
    assets.neutral.insert(key_l.clone(), x1);
    let (mut root, mut out, stance_pitch, resid) = eval(&assets)?;
    fly::reframe_root(&mut root, &rot([0.0, 1.0, 0.0], stance_pitch), &mut out);
    out.notes.push(format!(
        "stance: thorax x axis pitched {:.2} deg nose-down in the robot frame (front-hind tip plane); \
         mid-leg FTi neutral {:.2} -> {:.2} deg so the mid tips touch it (residual {:.1e} mm)",
        stance_pitch.to_degrees(),
        n0.to_degrees(),
        x1.to_degrees(),
        resid
    ));
    let stance_note = out.notes.last().cloned().unwrap_or_default();
    out.notes.extend(fly::density_check(&assets)?);
    let q = rot([0.0, 1.0, 0.0], stance_pitch);
    let mut written: HashMap<String, (usize, usize)> = HashMap::new();
    let mut female = Some((root, out));
    for &sex in &args.sexes {
        let (root, out) = match (sex, female.take()) {
            (Sex::Female, Some(f)) => f,
            _ => {
                let mut out = fly::Out::default();
                let mut root = fly::build(&assets, &mut out, sex)?;
                fly::reframe_root(&mut root, &q, &mut out);
                out.notes.push(stance_note.clone());
                if sex == Sex::Male {
                    fly::scale_tree(&mut root, fly::MALE_LENGTH_RATIO);
                }
                (root, out)
            }
        };
        emit(args, &assets, root, out, sex, &mut written)?;
    }
    Ok(())
}

/// Reports and writes one body variant. `written` holds the mesh and texture files already
/// written by an earlier variant (shared files are written once and must match).
fn emit(
    args: &Args,
    assets: &fly::Assets,
    root: Part,
    out: fly::Out,
    sex: Sex,
    written: &mut HashMap<String, (usize, usize)>,
) -> io::Result<()> {
    let lr = match sex {
        Sex::Female => 1.0,
        Sex::Male => fly::MALE_LENGTH_RATIO,
    };
    let (sex_name, suffix) = match sex {
        Sex::Female => ("female", ""),
        Sex::Male => ("male", "Male"),
    };
    let proto_name = format!("{}{suffix}", args.proto_name);
    let spec_file = match sex {
        Sex::Female => "body_spec.json",
        Sex::Male => "body_spec_male.json",
    };
    let cfg = proto::Cfg {
        s: args.scale,
        p: args.mass_exp,
    };

    // --- forward kinematics at the neutral pose (thorax frame, mm)
    let mut parts = Vec::new();
    root.walk(Pose::ident(), &mut parts);
    let mut tips = Vec::new();
    let mut lowest_other = f64::INFINITY;
    let mut low_caps: Vec<(String, f64, f64)> = Vec::new();
    let mut com = [0.0; 3];
    let mut mass = 0.0;
    for (p, w) in &parts {
        if p.physics {
            let (m, _) = proto::bounded(&p.inertial);
            com = add(com, scale(w.apply(p.inertial.c), m));
            mass += m;
        }
        for gm in &p.geoms {
            match gm {
                Geom::Sphere { c, r } => tips.push((p.name.clone(), w.apply(*c), *r)),
                Geom::Capsule(c) => {
                    let ax = w.dir(c.axis);
                    let cw = w.apply(c.center);
                    let z = cw[2] - (0.5 * c.height * ax[2]).abs() - c.radius;
                    lowest_other = lowest_other.min(z);
                    low_caps.push((p.name.clone(), z, w.t[2]));
                }
            }
        }
    }
    com = scale(com, 1.0 / mass);
    let min_tip = tips
        .iter()
        .map(|(_, c, r)| c[2] - r)
        .fold(f64::INFINITY, f64::min);
    let stand_z = -min_tip + 0.002;
    let contacts = tips.len();
    let (rows_pos, rows_torque, joint_rows) =
        fly::count_rows(&root, contacts, args.physical_hinge2);
    let est = |rows: usize| 2.0 + 48.7 * (rows as f64 / 454.0).powi(3);

    let mut report = String::new();
    let mut line = |s: String| {
        report.push_str(&s);
        report.push('\n');
    };
    line(format!(
        "== {proto_name} ({sex_name}, length ratio {lr}) | flygym commit {} | scale {} | mass rule L{}",
        assets.source_commit, args.scale, args.mass_exp
    ));
    line(format!(
        "total mass {:.4} mg real -> {:.4e} kg model; COM (thorax frame) {:.3} {:.3} {:.3} mm",
        mass * 1e3,
        cfg.mass(mass),
        com[0],
        com[1],
        com[2]
    ));
    let frac = |pred: &dyn Fn(&str) -> bool| -> f64 {
        parts
            .iter()
            .filter(|(p, _)| p.physics && pred(&p.name))
            .map(|(p, _)| proto::bounded(&p.inertial).0)
            .sum::<f64>()
            / mass
    };
    line(format!(
        "mass fractions: thorax+wings+halteres {:.1} %, head (+neck link) {:.1} %, abdomen {:.1} %, legs {:.1} % ({:.2} % each)",
        100.0 * frac(&|n| n == "thorax"),
        100.0 * frac(&|n| n == "head" || n == "neck_link"),
        100.0 * frac(&|n| n == "abdomen"),
        100.0 * frac(&|n| n.len() > 3 && n.as_bytes()[2] == b'_' && "lr".contains(&n[0..1])),
        100.0 * frac(&|n| n.len() > 3 && n.as_bytes()[2] == b'_' && "lr".contains(&n[0..1])) / 6.0,
    ));
    line(format!(
        "stand height (thorax origin) {:.4} mm real = {:.5} m model; lowest non-tip collider {:.4} mm above the tips",
        stand_z,
        cfg.len(stand_z),
        lowest_other - min_tip
    ));
    for (n, c, r) in &tips {
        line(format!(
            "  tip {n}: x {:.3} y {:.3} z-r {:.4} mm (dz {:.4})",
            c[0],
            c[1],
            c[2] - r,
            c[2] - r - min_tip
        ));
    }
    line(format!(
        "rows: {joint_rows} joint rows; position hold {rows_pos} (est. {:.1} ms/step), torque mode {rows_torque} (est. {:.1} ms/step), assuming {contacts} contacts",
        est(rows_pos),
        est(rows_torque)
    ));
    for (n, z, oz) in &low_caps {
        if *z - min_tip < 0.15 {
            line(format!(
                "  collider {n}: lowest {:.4} mm above the lowest tip (frame origin z {:.4})",
                z - min_tip,
                oz - min_tip
            ));
        }
    }
    for n in &out.notes {
        line(n.clone());
    }
    for l in proboscis_reach(&root, min_tip) {
        line(l);
    }
    let mut dofs = Vec::new();
    let mut ranges = Vec::new();
    for (p, _) in &parts {
        if let Some(j) = &p.joint {
            let kind = match j {
                Joint::Hinge { .. } => "HingeJoint",
                Joint::Hinge2 { .. } if args.physical_hinge2 => "Hinge2Joint",
                Joint::Hinge2 { .. } => "HingeJoint+link+HingeJoint",
            };
            for d in j.dofs() {
                if let Some(m) = &d.motor {
                    ranges.push(muscle::DofRange {
                        motor: m.clone(),
                        neutral: d.pos,
                        lo: d.lo,
                        hi: d.hi,
                    });
                }
                dofs.push(json!({
                    "motor": d.motor,
                    "sensor": d.sensor,
                    "solid": p.name,
                    "joint": kind,
                    "kinematic": !p.physics,
                    "axis": d.axis,
                    "neutral_rad": d.pos,
                    "min_rad": d.lo,
                    "max_rad": d.hi,
                    "range_source": d.range_src,
                    "stiffness_real_Nm_per_rad": d.k * 1e-9,
                    "damping_real_Nms_per_rad": d.c * 1e-9,
                    "stiffness_model": cfg.k(d.k),
                    "damping_model": cfg.c(d.c),
                    "max_torque_real_Nm": d.tau,
                    "max_torque_model": cfg.tau(d.tau),
                    "max_velocity_model": cfg.vel(d.vmax),
                }));
                line(format!(
                    "  {:<18} {:<12} n {:>7.3} [{:>7.3}, {:>7.3}] k {:>5.2} c {:>5.2}  {}",
                    d.motor.clone().unwrap_or_else(|| d.sensor.clone()),
                    kind,
                    d.pos,
                    d.lo,
                    d.hi,
                    d.k,
                    d.c,
                    d.range_src
                ));
            }
        }
    }
    if args.report {
        print!("{report}");
    }

    // --- outputs
    let protos = args.repo.join("webots_world/protos");
    let mdir = protos.join(MESH_SUBDIR);
    if !args.proto_only {
        fs::create_dir_all(mdir.join("textures"))?;
        for (file, m, prov) in &out.meshes {
            let key = (m.v.len(), m.f.len());
            if let Some(k) = written.get(file) {
                if *k != key {
                    return Err(io::Error::other(format!(
                        "{file}: the {sex_name} body would overwrite a shared mesh with a different one"
                    )));
                }
                continue;
            }
            written.insert(file.clone(), key);
            let derived = !prov.starts_with("Procedurally");
            let header = format!(
                "{file}: Drosophila melanogaster body mesh (millimetres, body-part frame)\n{prov}"
            );
            let path = mdir.join(file);
            m.write_obj(&path, &header)?;
            let lic = if derived {
                DERIVED_SIDECAR
            } else {
                MIT_SIDECAR
            };
            let mut p = path.as_os_str().to_owned();
            p.push(".license");
            fs::write(PathBuf::from(p), lic)?;
        }
        for (file, img, alpha) in &out.textures {
            if written.insert(format!("textures/{file}"), (0, 0)).is_some() {
                continue;
            }
            let path = mdir.join("textures").join(file);
            img.save_png(&path, *alpha)?;
            let mut p = path.as_os_str().to_owned();
            p.push(".license");
            fs::write(PathBuf::from(p), MIT_SIDECAR)?;
        }
        let lic = fs::read_to_string(args.assets.join("LICENSE"))?;
        fs::write(mdir.join("LICENSE"), &lic)?;
        fs::write(mdir.join("NOTICE"), notice(&assets.source_commit))?;
        // REUSE: the licence text itself, once per repository
        let reuse = args.repo.join("LICENSES/Apache-2.0.txt");
        if !reuse.exists() {
            let generic = lic.replace(
                "Copyright 2023-2026 The NeuroMechFly v2 Authors",
                "Copyright [yyyy] [name of copyright owner]",
            );
            fs::write(&reuse, generic)?;
        }
        let msk_rel =
            "src/flygym/assets/model/musculoskeletal/best_combined_arm_damping_stiff_cvt3.xml";
        let msk = fs::read_to_string(args.assets.join(msk_rel))?;
        let muscles = muscle::muscles(&msk, msk_rel, &ranges);
        let hinge = |n: &str| {
            parts
                .iter()
                .find(|(p, _)| p.name == n)
                .map(|(_, w)| w.t)
                .unwrap_or([f64::NAN; 3])
        };
        let wing = match &out.wing {
            Some((s0, s1, strips)) => {
                let (s0, s1) = (s0 * lr, s1 * lr);
                let strips: Vec<(f64, f64)> =
                    strips.iter().map(|&(s, c)| (s * lr, c * lr)).collect();
                // trapezoid moments of the chord distribution about the hinge (r from the hinge)
                let (mut area, mut m1, mut m2) = (0.0, 0.0, 0.0);
                for w in strips.windows(2) {
                    let (r, c) = (0.5 * (w[0].0 + w[1].0), 0.5 * (w[0].1 + w[1].1));
                    let dr = w[1].0 - w[0].0;
                    area += c * dr;
                    m1 += c * r * dr;
                    m2 += c * r * r * dr;
                }
                json!({
                    "source": "convex hull of the NeuroMechFly wing outline (left wing; the right is its mirror)",
                    "span_base_tip_from_hinge_real_mm": [s0, s1],
                    "length_real_mm": s1,
                    "area_real_mm2": area,
                    "r1_hat": m1 / (area * s1),
                    "r2_hat": (m2 / (area * s1 * s1)).sqrt(),
                    "strips_real_mm": strips,
                    "hinge_left_real_mm": hinge("lw_stroke_link"),
                    "hinge_right_real_mm": hinge("rw_stroke_link"),
                })
            }
            None => Value::Null,
        };
        let mut sites = Vec::new();
        let mut touch = Vec::new();
        for (p, _) in &parts {
            for st in &p.sites {
                sites.push(json!({
                    "name": st.name,
                    "def": format!("GUST_{}", st.name.to_uppercase()),
                    "solid": p.name,
                    "pos_real_mm": st.pos,
                    "end_real_mm": st.end,
                    "organ": st.organ,
                    "sensilla": st.sensilla,
                    "grns_per_sensillum": st.grns_per_sensillum,
                    "grn_classes": st.grn_classes,
                    "confidence": st.confidence,
                    "source": st.source,
                }));
            }
            if let Some(t) = &p.touch {
                touch.push(json!({
                    "name": t,
                    "solid": p.name,
                    "def": p.name.to_uppercase(),
                    "type": "bumper",
                    "units": "1 while the solid's collider touches another solid, else 0 (binary contact, no force)",
                }));
            }
        }
        let eyes = eyes_block(assets, &parts, &cfg);
        let muscles = match sex {
            Sex::Female => muscles,
            Sex::Male => json!({
                "reference": "female musculoskeletal model (the male is Froude-similar at the length ratio: \
                              lengths and moment arms x ratio, forces x ratio^3, D30)",
                "length_ratio_to_reference": lr,
                "female": muscles,
            }),
        };
        let spec = json!({
            "generator": "tools/drosophila-body",
            "sex": sex_name,
            "length_ratio_to_female": lr,
            "com_real_mm": com,
            "muscles": muscles,
            "gustatory_sites": sites,
            "gustatory_sites_source": "docs/research/drosophila-taste-feeding-2026-12-14/gustatory_sensilla.csv; \
                                       positions by rule on the body (D29)",
            "touch_sensors": touch,
            "eyes": eyes,
            "cuticle": {
                "description": cuticle_description(sex),
                "units": "relative surface amount (1 = one fly's own cuticle)",
                "source": "D45: female 7,11-heptacosadiene, male 7-tricosene (Ferveur 2005 Behav Genet \
                           35:279; Toda et al. 2012 J Neurogenet 26:350; Thistle et al. 2012 Cell 149:1140)",
            },
            "volatiles": {
                "description": volatile_description(sex),
                "units": "odour source strength: concentration (mol/L) x 1 mm at r >= 1 mm real (~ 1/r)",
                "source": "the male's 11-cis-vaccenyl acetate (cVA) for other flies' Or67d/Or65a \
                           neurons (Kurtovic et al. 2007 Nature 446:542; Ejima et al. 2007 Curr Biol \
                           17:599); virgin females carry none; strength an estimate",
            },
            "senses": {
                "contract": "drosophila_senses_v1",
                "channels": "docs/research/drosophila-io-map-2026-12-14/sensory_channels.csv",
                "substances": "a Solid (or Robot) description 'nm_substances: <name>=<mol/L> ...' gives \
                               the surface chemistry its contacts carry to the taste neurons",
            },
            "proboscis": proboscis_block(&parts, &cfg),
            "wing": wing,
            "flygym_commit": assets.source_commit,
            "units": "real-fly values in mm, g, N m; *_model values are SI after scaling",
            "scale": args.scale,
            "mass_exponent": args.mass_exp,
            "total_mass_real_g": mass,
            "stand_height_real_mm": stand_z,
            "rows_position_hold": rows_pos,
            "rows_torque_mode": rows_torque,
            "contacts_assumed": contacts,
            "joint_zero": "neutral: Webots position = anatomical angle - neutral_rad (D17)",
            "dofs": dofs,
        });
        write_with_sidecar(
            &mdir.join(spec_file),
            serde_json::to_string_pretty(&spec).unwrap().as_bytes(),
            PROTO_SIDECAR,
        )?;
    }
    let header = proto_header(
        &assets.source_commit,
        args,
        (rows_pos, rows_torque),
        &parts,
        sex,
    );
    let text = proto::write(
        &root,
        &out.apps,
        cfg,
        &proto::ProtoText {
            name: &proto_name,
            header: &header,
            stand_z,
            mesh_dir: MESH_SUBDIR,
            tethered: args.tethered,
            physical_hinge2: args.physical_hinge2,
            vis_scale: lr,
            description: robot_description(sex),
        },
    );
    let ppath = args
        .proto_out
        .clone()
        .unwrap_or_else(|| protos.join(format!("{proto_name}.proto")));
    write_with_sidecar(&ppath, text.as_bytes(), PROTO_SIDECAR)?;
    if let Some(dir) = &args.mjcf_out {
        // MuJoCo body (mjcf_out.rs): same parts, joints and appearances as the PROTO. Names
        // carry a per-sex prefix and the collision bits keep each body off itself while it
        // touches the world (contype 1) and the other sex, so both can share one world.
        fs::create_dir_all(dir)?;
        let (prefix, contype, conaffinity) = match sex {
            Sex::Female => ("f_", 2, 1 | 4),
            Sex::Male => ("m_", 4, 1 | 2),
        };
        let mesh_dir = relative_dir(dir, &protos.join(MESH_SUBDIR))?;
        let text = mjcf_out::write(
            &root,
            &out.apps,
            cfg,
            &mjcf_out::MjcfText {
                model: &proto_name,
                header: &header,
                prefix,
                stand_z,
                mesh_dir: &mesh_dir,
                vis_scale: lr,
                contype,
                conaffinity,
                description: cuticle_description(sex),
            },
        );
        let mpath = dir.join(format!("{proto_name}.xml"));
        write_with_sidecar(&mpath, text.as_bytes(), PROTO_SIDECAR)?;
        eprintln!("wrote {}", mpath.display());
    }
    eprintln!(
        "wrote {} ({} meshes, {} textures{})",
        ppath.display(),
        out.meshes.len(),
        out.textures.len(),
        if args.proto_only { ", PROTO only" } else { "" }
    );
    Ok(())
}

/// Cuticular hydrocarbons the body carries, as a substance table for other flies' taste
/// neurons (D45): the female's 7,11-heptacosadiene, the male's 7-tricosene.
fn cuticle_description(sex: Sex) -> &'static str {
    match sex {
        Sex::Female => "nm_substances: chc_711hd=1",
        Sex::Male => "nm_substances: chc_7t=1",
    }
}

/// Volatiles the body gives off, as an odour source for other flies' olfactory neurons: the
/// male's cVA (Or67d/Or65a); a virgin female none. The strength is an estimate.
fn volatile_description(sex: Sex) -> &'static str {
    match sex {
        Sex::Female => "",
        Sex::Male => "nm_odours: cva=5e-6",
    }
}

/// The Robot description of the PROTO: the cuticle, then the volatiles (';'-separated
/// sections, fly_senses.hpp). The MuJoCo body keeps the cuticle only: the fly-pair arena
/// places the male's cVA source at his abdomen.
fn robot_description(sex: Sex) -> &'static str {
    match sex {
        Sex::Female => "nm_substances: chc_711hd=1",
        Sex::Male => "nm_substances: chc_7t=1; nm_odours: cva=5e-6",
    }
}

/// The eye cameras and the ommatidium optical axes (NeuroMechFly v2 eye model, D46).
fn eyes_block(assets: &fly::Assets, parts: &[(&Part, Pose)], cfg: &proto::Cfg) -> Value {
    let v = &assets.vision;
    let mut cams = Vec::new();
    for (p, _) in parts {
        for c in &p.cameras {
            cams.push(json!({
                "name": c.name,
                "def": c.name.to_uppercase(),
                "solid": p.name,
                "pos_real_mm": c.pose.t,
                "rotation_cols": [col(&c.pose.r, 0), col(&c.pose.r, 1), col(&c.pose.r, 2)],
                "frame": "Webots camera: x optical axis, y left, z up",
                "field_of_view_h_rad": c.fov_h,
                "width": c.width,
                "height": c.height,
                "near_model_m": cfg.len(0.02),
            }));
        }
    }
    let items: Vec<Value> = v
        .ommatidia()
        .iter()
        .enumerate()
        .map(|(i, (d, px))| {
            json!({
                "id": format!("{i:03}"),
                "type": if v.pale[i] { "pale" } else { "yellow" },
                "dir_cam": d,
                "pixels": px,
            })
        })
        .collect();
    json!({
        "source": "NeuroMechFly v2 (flygym vision.yaml, vision/ommatidia_id_map.npy, pale_mask.npy): \
                   cameras at the vision.yaml poses (MuJoCo eulerseq XYZ), ommatidium axes = mean \
                   raw-camera view direction of each ommatidium's corrected-image pixels \
                   (flygym fisheye lookup)",
        "cameras": cams,
        "hidden_from_eyes": ["THORAX_VIS", "HEAD_VIS", "ROSTRUM_VIS", "HAUSTELLUM_VIS", "LF_COXA_VIS", "RF_COXA_VIS"],
        "fisheye": {"k": v.fisheye_k, "zoom": v.fisheye_zoom, "raw_rows": v.raw_rows, "raw_cols": v.raw_cols, "fovy_deg": v.fovy_deg},
        "acceptance_fwhm_deg": fly::OMMATIDIUM_ACCEPTANCE_DEG,
        "acceptance_source": "Gonzalez-Bellido et al. 2011 PNAS 108:4224 (light-adapted R1-R6, about 4.5 deg)",
        "photoreceptors": "R1-6 Rh1 broadband (0.5 G + 0.5 B); R7 pale Rh3 / yellow Rh4 (UV: blue channel, the renderer has no UV); R8 pale Rh5 (B) / yellow Rh6 (G)",
        "ommatidia": items,
    })
}

/// Proboscis motors (D26), in chain order.
const PROBOSCIS_MOTORS: [&str; 6] = [
    "rostrum_pitch",
    "haustellum_yaw",
    "haustellum_pitch",
    "labellum_pitch",
    "labellum_l_open",
    "labellum_r_open",
];

/// One side's full proboscis muscle drive as a fraction of stiffness x the largest
/// excursion from neutral: a bilateral pair holds the far end of the range at 110 % (D27).
const PROBOSCIS_SIDE_DRIVE: f64 = 0.55;

fn proboscis_block(parts: &[(&Part, Pose)], cfg: &proto::Cfg) -> Value {
    let mut dofs = Vec::new();
    for m in PROBOSCIS_MOTORS {
        for (p, _) in parts {
            let Some(j) = &p.joint else { continue };
            for d in j.dofs() {
                if d.motor.as_deref() != Some(m) {
                    continue;
                }
                let span = (d.hi - d.pos).max(d.pos - d.lo);
                let unit = PROBOSCIS_SIDE_DRIVE * d.k * 1e-9 * span;
                dofs.push(json!({
                    "motor": m,
                    "solid": p.name,
                    "stiffness_real_Nm_per_rad": d.k * 1e-9,
                    "max_excursion_rad": span,
                    "muscle_torque_unit_real_Nm": unit,
                    "muscle_torque_unit_model": cfg.tau(unit),
                }));
            }
        }
    }
    json!({
        "rule": "one side's full drive per DOF = side_drive_fraction x stiffness x the largest \
                 excursion from neutral (a bilateral pair holds the far end at 110 %); a class's \
                 share is the unit / its motor neurons per side x its gain (D27); no force-length \
                 or force-velocity terms (no musculoskeletal proboscis data)",
        "side_drive_fraction": PROBOSCIS_SIDE_DRIVE,
        "activation": "intermediate class kinetics: tau_act 12.3 ms, tau_deact 49 ms (real), x sqrt(scale) in the model",
        "sign": "+ = protraction (rostrum), leftward yaw, extension (haustellum, labellum), opening (lobes)",
        "dofs": dofs,
    })
}

/// World pose of a part's frame with some joints moved to `q` (motor -> anatomical angle).
fn posed(p: &Part, q: &HashMap<&str, f64>) -> Pose {
    let about = |anchor: V3, axis: V3, ang: f64| -> Pose {
        let r = rot(axis, ang);
        Pose::new(r, sub(anchor, mvec(&r, anchor)))
    };
    let dq = |d: &fly::Dof| {
        d.motor
            .as_deref()
            .and_then(|m| q.get(m))
            .map_or(0.0, |v| v - d.pos)
    };
    match &p.joint {
        Some(Joint::Hinge { anchor, d }) => about(*anchor, d.axis, dq(d)).mul(&p.pose),
        Some(Joint::Hinge2 { anchor, d1, d2 }) => {
            let a2 = mvec(&rot(d1.axis, d1.pos), d2.axis);
            about(*anchor, d1.axis, dq(d1))
                .mul(&about(*anchor, a2, dq(d2)))
                .mul(&p.pose)
        }
        None => p.pose,
    }
}

/// Lowest labellum collider point at the neutral pose and with the proboscis extended, as
/// height above the stance plane (the floor) and x in the robot frame.
fn proboscis_reach(root: &Part, floor: f64) -> Vec<String> {
    fn walk(p: &Part, w: Pose, q: &HashMap<&str, f64>, low: &mut Option<V3>) {
        let w = w.mul(&posed(p, q));
        if p.touch.is_some() {
            for g in &p.geoms {
                if let Geom::Capsule(c) = g {
                    let ax = w.dir(c.axis);
                    let cw = w.apply(c.center);
                    let z = cw[2] - (0.5 * c.height * ax[2]).abs() - c.radius;
                    if low.is_none_or(|l| z < l[2]) {
                        *low = Some([cw[0], cw[1], z]);
                    }
                }
            }
        }
        for c in &p.children {
            walk(c, w, q, low);
        }
    }
    let mut dofs = HashMap::new();
    let mut ps = Vec::new();
    root.walk(Pose::ident(), &mut ps);
    for (p, _) in &ps {
        if let Some(j) = &p.joint {
            for d in j.dofs() {
                if let Some(m) = &d.motor {
                    dofs.insert(m.clone(), (d.pos, d.lo, d.hi));
                }
            }
        }
    }
    let Some(&(rn, rlo, rhi)) = dofs.get("rostrum_pitch") else {
        return Vec::new();
    };
    let &(hn, hlo, hhi) = dofs.get("haustellum_pitch").unwrap_or(&(0.0, 0.0, 0.0));
    let &(_, _, lhi) = dofs.get("labellum_pitch").unwrap_or(&(0.0, 0.0, 0.0));
    // McKellar et al. 2020: rest to feeding, rostrum +75-81 deg, haustellum +92-100 deg
    let cases: [(&str, Vec<(&str, f64)>); 3] = [
        ("neutral", vec![]),
        (
            "feeding (McKellar 2020: rostrum +78, haustellum +96 deg from rest)",
            vec![
                ("rostrum_pitch", (rn + 78.0 * fly::DEG).clamp(rlo, rhi)),
                ("haustellum_pitch", (hn + 96.0 * fly::DEG).clamp(hlo, hhi)),
            ],
        ),
        (
            "full range (rostrum, haustellum and labellum at their maxima)",
            vec![
                ("rostrum_pitch", rhi),
                ("haustellum_pitch", hhi),
                ("labellum_pitch", lhi),
            ],
        ),
    ];
    let mut out = Vec::new();
    for (what, qs) in cases {
        let q: HashMap<&str, f64> = qs.into_iter().collect();
        let mut low = None;
        walk(root, Pose::ident(), &q, &mut low);
        if let Some(l) = low {
            out.push(format!(
                "proboscis reach, {what}: lowest labellum point {:.3} mm above the floor at x {:.3} mm",
                l[2] - floor,
                l[0]
            ));
        }
    }
    out
}

fn proto_header(
    commit: &str,
    args: &Args,
    (rows_pos, rows_torque): (usize, usize),
    parts: &[(&Part, Pose)],
    sex: Sex,
) -> String {
    let mut motors = Vec::new();
    let mut passive = Vec::new();
    for (p, _) in parts {
        if let Some(j) = &p.joint {
            for d in j.dofs() {
                match &d.motor {
                    Some(m) => motors.push(m.clone()),
                    None => passive.push(d.sensor.clone()),
                }
            }
        }
    }
    let multi = if args.physical_hinge2 {
        "Multi-axis joints: Hinge2Joint for two axes (needs a Webots with the axis-2 stop fix,\n\
         cyberbotics/webots#7191: nm-r2027a-acoustics-2 or later), plus a HingeJoint through\n\
         a light link solid for a third (Webots BallJoint mis-maps motor axes when the\n\
         parent is rotated, so it is not used)."
    } else {
        "Multi-axis joints: HingeJoints in series through light link solids (Webots BallJoint\n\
         mis-maps motor axes when the parent is rotated; Hinge2Joint applies its axis-2 stops\n\
         with the wrong sign, so neither is used)."
    };
    let mut h = String::new();
    h.push_str(&format!(
        "license: MIT AND Apache-2.0\n\
         license url: https://www.apache.org/licenses/LICENSE-2.0\n\
         tags: nonDeterministic\n\
         \n\
         Drosophila melanogaster {sex} body for AARNN embodiment (generated, do not edit).\n\
         Generated by tools/drosophila-body from NeuroMechFly v2 (flygym commit {commit}):\n\
         rigging, neutral pose, meshes and colours (Apache-2.0, Copyright 2023-2026 The\n\
         NeuroMechFly v2 Authors; see {MESH_SUBDIR}/NOTICE). Joint passive parameters and\n\
         ranges from flybody and the NeuroMechFly musculoskeletal front-leg model.\n\
         Cite: Lobato-Rios et al. 2022 Nat Methods; Wang-Chen et al. 2024 Nat Methods;\n\
         flybody (DeepMind/Janelia, packaged in flygym); Ozdil et al. 2026, ICLR, arXiv 2509.06426.\n\
         \n\
         Frame: ENU, x forward, z up. Geometric scale {s} x real fly; masses scale with L^{p};\n\
         torques, stiffness and damping are Froude-scaled (see body_spec.json).\n\
         {multi}\n\
         Wings are kinematic (no physics; mass lumped in the thorax). Halteres and antennae\n\
         are rigid. ODE rows: {rows_pos} under position hold, {rows_torque} with motors in torque mode.\n\
         Joint zero is the neutral pose (Webots springs pull toward 0): a joint position is the\n\
         anatomical angle minus neutral_rad in body_spec.json.\n\
         \n\
         Motors ({n} RotationalMotor, each with PositionSensor \"<motor>_sensor\"):\n",
        s = args.scale,
        p = args.mass_exp,
        n = motors.len(),
        sex = match sex {
            Sex::Female => "female",
            Sex::Male => "male (Froude-similar to the female at length ratio 0.88; D30)",
        },
    ));
    for chunk in motors.chunks(6) {
        h.push_str(&format!("  {}\n", chunk.join(" ")));
    }
    h.push_str(&format!(
        "Passive tarsal joints (spring, no motor; PositionSensor only):\n  {}\n",
        passive.join(" ")
    ));
    let mut touch = Vec::new();
    let mut sites = 0;
    for (p, _) in parts {
        if let Some(t) = &p.touch {
            touch.push(t.clone());
        }
        sites += p.sites.len();
    }
    let cams: Vec<String> = parts
        .iter()
        .flat_map(|(p, _)| p.cameras.iter().map(|c| c.name.clone()))
        .collect();
    h.push_str(&format!(
        "TouchSensors (bumper, labellar lobes): {}\n\
         Gustatory sensillum sites: {sites} named Pose nodes (DEF GUST_<NAME>), listed with their\n\
         sensillum counts and GRN classes in body_spec.json.\n\
         Eye cameras (NeuroMechFly v2 poses; ommatidium axes in body_spec.json): {}\n\
         Cuticle: the description field is the body's surface chemistry for other flies'\n\
         taste neurons (nm_substances, D45).\n",
        touch.join(" "),
        cams.join(" ")
    ));
    if !volatile_description(sex).is_empty() {
        h.push_str(
            "Volatiles: the description's nm_odours section is the odour the body gives off for\n\
             other flies' olfactory neurons (the male's cVA, for Or67d/Or65a).\n",
        );
    }
    h
}

fn notice(commit: &str) -> String {
    format!(
        "Drosophila melanogaster body meshes for Webots\n\
         ==============================================\n\
         \n\
         The OBJ meshes in this directory whose .license file names Apache-2.0 are derived\n\
         from NeuroMechFly v2, distributed with flygym (https://github.com/NeLy-EPFL/flygym),\n\
         commit {commit}, files src/flygym/assets/model/neuromechfly/meshes/\n\
         simplified_max2000faces/*.stl, rigging.yaml, pose/ and visuals.yaml.\n\
         \n\
           Copyright 2023-2026 The NeuroMechFly v2 Authors\n\
           (Neuroengineering Laboratory, EPFL)\n\
           Licensed under the Apache License, Version 2.0 (see LICENSE in this directory).\n\
         \n\
         Modifications (masterkiga, 2026): converted from binary STL to Wavefront OBJ in\n\
         millimetres; re-posed to the neutral pose; merged per rigid body; right-side parts\n\
         mirrored from the left; small tarsal and antennal meshes decimated; texture\n\
         coordinates added. These files are modified versions of the originals.\n\
         \n\
         Joint ranges and passive parameters were taken from flybody (as packaged in flygym)\n\
         and from the NeuroMechFly musculoskeletal front-leg model in the same commit.\n\
         body_spec.json also lists that model's muscle-tendon paths as computed tendon\n\
         lengths and moment arms, with its Hill-type muscle parameters\n\
         (musculoskeletal/best_combined_arm_damping_stiff_cvt3.xml).\n\
         \n\
         Textures (textures/*.png), bristles, hairs, claws, pulvilli, ocelli and arista\n\
         branches are original procedural work (MIT), generated by tools/drosophila-body.\n\
         \n\
         Please cite:\n\
           Lobato-Rios et al. (2022) Nature Methods 19:620-627,\n\
             doi:10.1038/s41592-022-01466-7.\n\
           Wang-Chen et al. (2024) Nature Methods 21:2353-2362,\n\
             doi:10.1038/s41592-024-02497-y.\n\
           Ozdil et al. (2026) ICLR, arXiv 2509.06426 (musculoskeletal front-leg model).\n\
           flybody (DeepMind / HHMI Janelia), the source of the joint ranges and passive\n\
             parameters, as packaged in flygym.\n"
    )
}

/// `to` relative to `from` (both directories; created or existing), with '/' separators.
fn relative_dir(from: &Path, to: &Path) -> io::Result<String> {
    let a = fs::canonicalize(from)?;
    let b = fs::canonicalize(to)?;
    let ac: Vec<_> = a.components().collect();
    let bc: Vec<_> = b.components().collect();
    let common = ac.iter().zip(bc.iter()).take_while(|(x, y)| x == y).count();
    let mut parts: Vec<String> = vec!["..".to_string(); ac.len() - common];
    for c in &bc[common..] {
        parts.push(c.as_os_str().to_string_lossy().to_string());
    }
    Ok(if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    })
}
