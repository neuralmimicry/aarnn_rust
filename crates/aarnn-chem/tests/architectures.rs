// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A world gives the same bits on every architecture, so its tiles can be
//! spread over x86-64 and ARM64 workers. CI runs this on both.
//!
//! The world is written with plain numbers: std's `exp`, `powf`, `sin` and
//! `cos` may differ in the last bit between platforms. A real world calls
//! them once, on the host that builds its spec, and every worker receives
//! the results.

use aarnn_chem::geometry::{GridSpec, IDENTITY, Primitive, Shape};
use aarnn_chem::scenery::{
    Boundary, Scenery, SmallGeometry, SmallSurface, SpeciesSpec, SurfaceSpec, WorldSpec,
};
use aarnn_chem::transport::{Emitter, FrameInput, World};
use std::sync::Arc;

/// Hash of the final state on x86-64 Linux.
const EXPECTED: u64 = 0xc98c_7c53_c884_f340;

fn world() -> Arc<Scenery> {
    let solid =
        |name: &str, pos: [f64; 3], shape: Shape| Primitive::new(name, pos, IDENTITY, shape);
    let species = |id: &str, d: f64, ambient: f64| SpeciesSpec {
        id: id.into(),
        diffusivity_m2_s: d,
        ambient_mol_m3: ambient,
        initial_mol_m3: ambient,
        provenance: "test".into(),
    };
    Arc::new(
        Scenery::build(WorldSpec {
            grid: GridSpec {
                origin: [0.0; 3],
                h: 0.5e-3,
                dims: [32, 28, 12],
            },
            primitives: vec![
                solid("floor", [0.0, 0.0, 0.5e-3], Shape::Plane),
                solid(
                    "wall",
                    [11.1e-3, 7.3e-3, 2.2e-3],
                    Shape::Box {
                        half: [0.7e-3, 4.1e-3, 1.9e-3],
                    },
                ),
                solid(
                    "post",
                    [4.3e-3, 9.7e-3, 2.4e-3],
                    Shape::Cylinder {
                        radius: 1.3e-3,
                        half_height: 1.9e-3,
                    },
                ),
                solid(
                    "drop",
                    [7.2e-3, 5.1e-3, 0.7e-3],
                    Shape::Ellipsoid {
                        radii: [1.1e-3, 0.9e-3, 0.8e-3],
                    },
                ),
            ],
            species: vec![species("a", 1.6e-5, 0.017), species("b", 2.5e-5, 0.6)],
            boundary: Boundary::Open,
            surfaces: vec![SurfaceSpec {
                primitive: "drop".into(),
                species: "b".into(),
                c_eq_mol_m3: 1.28,
                provenance: "test".into(),
            }],
            small_surfaces: vec![SmallSurface {
                name: "speck".into(),
                pos: [9.1e-3, 9.2e-3, 2.1e-3],
                radius_m: 5e-5,
                geometry: SmallGeometry::Sphere,
                species: "a".into(),
                c_eq_mol_m3: 0.3,
                provenance: "test".into(),
            }],
            domain_seeds: vec![],
            temperature_k: 298.15,
            pressure_pa: 101_325.0,
        })
        .unwrap(),
    )
}

#[test]
fn a_world_ends_with_the_same_bits_on_every_architecture() {
    let mut world = World::new(world());
    for frame in 0..8 {
        let k = f64::from(frame);
        world.step(
            0.013,
            &FrameInput {
                wind: [0.003 * k, -0.002, 0.0005 * k],
                emitters: vec![
                    Emitter {
                        species: 0,
                        pos: [7.3e-3 + 1.1e-4 * k, 8.6e-3, 2.1e-3],
                        rate_mol_s: 4.3e-11,
                    },
                    Emitter {
                        species: 1,
                        pos: [5.9e-3, 3.2e-3 + 1.7e-4 * k, 3.7e-3],
                        rate_mol_s: 2.1e-10,
                    },
                ],
            },
        );
    }
    let hash = world.hash();
    println!("architecture hash {hash:#018x}");
    assert_eq!(hash, EXPECTED, "{hash:#018x}");
}
