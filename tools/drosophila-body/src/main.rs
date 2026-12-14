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
//!                 [--physical-hinge2]
//! ```

mod fly;
mod math;
mod mesh;
mod mjcf;
mod muscle;
mod proto;
mod texture;

use fly::{Geom, Joint, Part};
use math::*;
use serde_json::{json, Value};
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
    /// Physical 2-DOF joints as Hinge2Joint: only for a Webots with the axis-2 stop fix
    /// (cyberbotics/webots#7191, nm-r2027a-acoustics-2 or later).
    physical_hinge2: bool,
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
        physical_hinge2: false,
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
            "--physical-hinge2" => a.physical_hinge2 = true,
            "-h" | "--help" => {
                return Err("usage: drosophila-body --assets DIR --repo DIR [--scale S] \
                     [--mass-rule l2|l3] [--proto-name N] [--proto-out FILE] [--proto-only] [--tethered] [--report] \
                     [--physical-hinge2]"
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
        let root = fly::build(assets, &mut out)?;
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
    out.notes.extend(fly::density_check(&assets)?);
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
        "flygym commit {} | scale {} | mass rule L{}",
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
        let spec = json!({
            "generator": "tools/drosophila-body",
            "com_real_mm": com,
            "muscles": muscles,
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
            &mdir.join("body_spec.json"),
            serde_json::to_string_pretty(&spec).unwrap().as_bytes(),
            PROTO_SIDECAR,
        )?;
    }
    let header = proto_header(&assets.source_commit, args, rows_pos, rows_torque, &parts);
    let text = proto::write(
        &root,
        &out.apps,
        cfg,
        &proto::ProtoText {
            name: &args.proto_name,
            header: &header,
            stand_z,
            mesh_dir: MESH_SUBDIR,
            tethered: args.tethered,
            physical_hinge2: args.physical_hinge2,
        },
    );
    let ppath = args
        .proto_out
        .clone()
        .unwrap_or_else(|| protos.join(format!("{}.proto", args.proto_name)));
    write_with_sidecar(&ppath, text.as_bytes(), PROTO_SIDECAR)?;
    eprintln!(
        "wrote {} ({} meshes, {} textures{})",
        ppath.display(),
        out.meshes.len(),
        out.textures.len(),
        if args.proto_only { ", PROTO only" } else { "" }
    );
    Ok(())
}

fn proto_header(
    commit: &str,
    args: &Args,
    rows_pos: usize,
    rows_torque: usize,
    parts: &[(&Part, Pose)],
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
         Drosophila melanogaster body for AARNN embodiment (generated, do not edit).\n\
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
    ));
    for chunk in motors.chunks(6) {
        h.push_str(&format!("  {}\n", chunk.join(" ")));
    }
    h.push_str(&format!(
        "Passive tarsal joints (spring, no motor; PositionSensor only):\n  {}\n",
        passive.join(" ")
    ));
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
