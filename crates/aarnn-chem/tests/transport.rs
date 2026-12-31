// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Transport tests: conservation, sealing, the analytic point source, and
//! bit-identical tiling (T0).

use aarnn_chem::geometry::{GridSpec, IDENTITY, Primitive, Shape, rot_z};
use aarnn_chem::scenery::{
    Boundary, Scenery, SmallGeometry, SmallSurface, SpeciesSpec, SurfaceSpec, WorldSpec,
};
use aarnn_chem::transport::{Emitter, FrameInput, TiledWorld, World};
use std::sync::Arc;

fn species(id: &str, d: f64) -> SpeciesSpec {
    SpeciesSpec {
        id: id.into(),
        diffusivity_m2_s: d,
        ambient_mol_m3: 0.0,
        initial_mol_m3: 0.0,
        provenance: "test".into(),
    }
}

fn spec(dims: [usize; 3], h: f64, prims: Vec<Primitive>, boundary: Boundary) -> WorldSpec {
    WorldSpec {
        grid: GridSpec {
            origin: [0.0; 3],
            h,
            dims,
        },
        primitives: prims,
        species: vec![species("a", 1e-5), species("b", 2.5e-5)],
        boundary,
        surfaces: vec![],
        small_surfaces: vec![],
        domain_seeds: vec![],
        temperature_k: 298.15,
        pressure_pa: 101_325.0,
    }
}

/// A closed cylindrical chamber made of overlapping wall boxes and a lid, as
/// the fly arena builds it, standing on a floor plane.
fn chamber(center: [f64; 3], r: f64, height: f64, wall: f64) -> Vec<Primitive> {
    let mut v = vec![Primitive::new(
        "floor",
        [0.0, 0.0, center[2]],
        IDENTITY,
        Shape::Plane,
    )];
    let n = 40;
    let seg = 2.0 * std::f64::consts::PI * r / n as f64;
    for k in 0..n {
        let a = 2.0 * std::f64::consts::PI * k as f64 / n as f64;
        v.push(Primitive::new(
            &format!("wall{k}"),
            [
                center[0] + r * a.cos(),
                center[1] + r * a.sin(),
                center[2] + height / 2.0,
            ],
            rot_z(a),
            Shape::Box {
                half: [wall / 2.0, seg * 0.6, height / 2.0],
            },
        ));
    }
    v.push(Primitive::new(
        "lid",
        [center[0], center[1], center[2] + height + wall / 2.0],
        IDENTITY,
        Shape::Cylinder {
            radius: r + wall,
            half_height: wall / 2.0,
        },
    ));
    v
}

#[test]
fn sealed_chamber_conserves_mass_and_keeps_outside_sources_out() {
    let h = 0.5e-3;
    let c = [10e-3, 10e-3, 1e-3];
    let prims = chamber(c, 6e-3, 4e-3, 0.4e-3);
    let sc = Arc::new(Scenery::build(spec([40, 40, 14], h, prims, Boundary::Open)).unwrap());
    let inside = [10e-3, 10e-3, 3e-3];
    let outside = [2e-3, 2e-3, 3e-3];
    assert!(!sc.connected(inside, outside), "the chamber leaks");
    assert!(sc.thin_wall_faces > 0 || sc.components >= 2);
    let mut w = World::new(sc.clone());
    let input = FrameInput {
        wind: [0.0, 0.0, 0.0],
        emitters: vec![
            Emitter {
                species: 0,
                pos: inside,
                rate_mol_s: 1e-9,
            },
            Emitter {
                species: 1,
                pos: outside,
                rate_mol_s: 1e-9,
            },
        ],
    };
    for _ in 0..50 {
        w.step(0.01, &input);
    }
    // Species a: everything emitted is still inside (no open faces lead out).
    let amount = w.amount(0);
    let rel = (amount - w.emitted_mol[0]).abs() / w.emitted_mol[0];
    assert!(rel < 1e-12, "mass error {rel}");
    // Species b was emitted outside: none of it is inside.
    let s = w.sample(inside).unwrap();
    assert_eq!(s[1], 0.0);
    assert!(s[0] > 0.0);
}

/// Complementary error function (Numerical Recipes erfcc, |rel err| < 1.2e-7).
fn erfc(x: f64) -> f64 {
    let z = x.abs();
    let t = 1.0 / (1.0 + 0.5 * z);
    let r = t
        * (-z * z - 1.265_512_23
            + t * (1.000_023_68
                + t * (0.374_091_96
                    + t * (0.096_784_18
                        + t * (-0.186_288_06
                            + t * (0.278_868_07
                                + t * (-1.135_203_98
                                    + t * (1.488_515_87
                                        + t * (-0.822_152_23 + t * 0.170_872_77)))))))))
            .exp();
    if x >= 0.0 { r } else { 2.0 - r }
}

/// Relative errors at 1, 2 and 3 mm from a continuous point source, 0.2 s
/// after it starts in free space, against
/// c(r, t) = q / (4 pi D r) erfc(r / (2 sqrt(D t))).
fn point_source_errors(h: f64, n: usize) -> [f64; 3] {
    let (d, q, t_end) = (1e-5, 1e-9, 0.2);
    let mut s = spec([n, n, n], h, vec![], Boundary::Open);
    s.species = vec![species("a", d)];
    let mut w = World::new(Arc::new(Scenery::build(s).unwrap()));
    let mid = (n as f64 / 2.0) * h;
    let input = FrameInput {
        wind: [0.0; 3],
        emitters: vec![Emitter {
            species: 0,
            pos: [mid, mid, mid],
            rate_mol_s: q,
        }],
    };
    for _ in 0..20 {
        w.step(t_end / 20.0, &input);
    }
    [1e-3, 2e-3, 3e-3].map(|r: f64| {
        let exact = q / (4.0 * std::f64::consts::PI * d * r) * erfc(r / (2.0 * (d * t_end).sqrt()));
        w.sample([mid + r, mid, mid]).unwrap()[0] / exact - 1.0
    })
}

#[test]
fn point_source_converges_to_the_analytic_solution() {
    // The scheme is second order in h (its time step scales as h^2), so
    // halving h must cut every error about four-fold. A source one cell wide
    // is seen 3.2 % too strong at 4 cells and about 1.2 % at 8 and 12.
    let coarse = point_source_errors(0.5e-3, 31);
    let fine = point_source_errors(0.25e-3, 61);
    println!("relative errors at 1, 2, 3 mm: h 0.5 mm {coarse:?}, h 0.25 mm {fine:?}");
    for i in 0..3 {
        assert!(coarse[i] / fine[i] > 3.5, "{coarse:?} -> {fine:?}");
    }
    assert!(
        fine[0].abs() < 0.035 && fine[1].abs() < 0.015 && fine[2].abs() < 0.015,
        "{fine:?}"
    );
}

#[test]
fn surface_holds_the_closed_box_at_equilibrium() {
    let h = 1e-3;
    let mut s = spec(
        [12, 12, 12],
        h,
        vec![Primitive::new(
            "pool",
            [6e-3, 6e-3, 1e-3],
            IDENTITY,
            Shape::Box {
                half: [3e-3, 3e-3, 1e-3],
            },
        )],
        Boundary::NoFlux,
    );
    s.species = vec![species("h2o", 2.5e-5)];
    s.surfaces = vec![SurfaceSpec {
        primitive: "pool".into(),
        species: "h2o".into(),
        c_eq_mol_m3: 1.28,
        provenance: "test".into(),
    }];
    let sc = Arc::new(Scenery::build(s).unwrap());
    let mut w = World::new(sc);
    for _ in 0..200 {
        w.step(0.1, &FrameInput::default());
    }
    let v = w.sample([6e-3, 6e-3, 10e-3]).unwrap()[0];
    assert!((v - 1.28).abs() < 1e-3, "{v}");
}

fn busy_world() -> Arc<Scenery> {
    let h = 0.5e-3;
    let mut prims = chamber([8e-3, 8e-3, 0.5e-3], 5e-3, 3.5e-3, 0.4e-3);
    prims.push(Primitive::new(
        "drop",
        [7e-3, 8e-3, 0.9e-3],
        IDENTITY,
        Shape::Ellipsoid {
            radii: [0.8e-3, 0.8e-3, 0.5e-3],
        },
    ));
    let mut s = spec([33, 31, 11], h, prims, Boundary::Open);
    s.species[1].ambient_mol_m3 = 0.016;
    s.species[1].initial_mol_m3 = 0.016;
    s.surfaces = vec![SurfaceSpec {
        primitive: "drop".into(),
        species: "b".into(),
        c_eq_mol_m3: 1.1,
        provenance: "test".into(),
    }];
    s.small_surfaces = vec![SmallSurface {
        name: "speck".into(),
        pos: [9e-3, 9e-3, 2e-3],
        radius_m: 5e-5,
        geometry: SmallGeometry::Sphere,
        species: "a".into(),
        c_eq_mol_m3: 0.3,
        provenance: "test".into(),
    }];
    Arc::new(Scenery::build(s).unwrap())
}

fn busy_inputs() -> Vec<FrameInput> {
    (0..6)
        .map(|k| FrameInput {
            wind: [0.002 * k as f64, -0.001, 0.0],
            emitters: vec![
                Emitter {
                    species: 0,
                    pos: [7.3e-3 + 1e-4 * k as f64, 8.6e-3, 2.1e-3],
                    rate_mol_s: 4e-11,
                },
                Emitter {
                    species: 1,
                    pos: [9.1e-3, 7.2e-3 + 2e-4 * k as f64, 1.7e-3],
                    rate_mol_s: 2e-10,
                },
                Emitter {
                    species: 0,
                    pos: [1e-3, 1e-3, 1e-3],
                    rate_mol_s: 1e-9,
                },
            ],
        })
        .collect()
}

#[test]
fn t0_tiles_give_the_same_bits_as_the_whole_grid() {
    let sc = busy_world();
    let inputs = busy_inputs();
    let mut whole = World::new(sc.clone());
    for inp in &inputs {
        whole.step(0.013, inp);
    }
    let reference = whole.hash();
    for (counts, halo) in [
        ([1, 1, 1], 1),
        ([2, 1, 1], 1),
        ([2, 2, 1], 2),
        ([3, 2, 2], 3),
        ([4, 1, 1], 5),
    ] {
        let mut tiled = TiledWorld::new(sc.clone(), counts, halo);
        for inp in &inputs {
            tiled.step(0.013, inp);
        }
        assert_eq!(
            tiled.hash(),
            reference,
            "tiles {counts:?} halo {halo} differ from the whole grid"
        );
    }
}
