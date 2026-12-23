// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A small synthetic SONATA circuit written with the crate's own HDF5
//! writer, for tests and demonstrations. It exercises what real circuits
//! use: several node and edge populations (biophysical, point and virtual
//! cells; chemical and electrical edges), CSV type tables merged with HDF5
//! groups, `@library` enumerations, `dynamics_params`, two edge groups in one
//! population, `NaN` values, CSR indices, short-term plasticity, node sets
//! (property, id list, population and compound) and SWC, ASC and H5v1
//! morphologies (with organelles), including a mammalian multipolar cell and
//! a fly unipolar cell.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::json;

use crate::h5::{Dtype, H5Attr, H5Dataset, H5Group, StrPad, Values, write_file};

fn vstr() -> Dtype {
    Dtype::Str {
        vlen: true,
        size: 0,
        utf8: true,
        pad: StrPad::NullTerminate,
    }
}

fn ds(name: &str, dtype: Dtype, shape: Vec<u64>, values: Values) -> H5Dataset {
    H5Dataset {
        name: name.into(),
        dtype,
        shape,
        chunks: None,
        resizable: false,
        attrs: Vec::new(),
        values,
    }
}

fn int(size: u8, signed: bool) -> Dtype {
    Dtype::Int {
        size,
        signed,
        big_endian: false,
    }
}

fn float(size: u8) -> Dtype {
    Dtype::Float {
        size,
        big_endian: false,
    }
}

fn u64s(name: &str, v: &[u64]) -> H5Dataset {
    ds(
        name,
        int(8, false),
        vec![v.len() as u64],
        Values::U64(v.to_vec()),
    )
}

fn i64s(name: &str, v: &[i64]) -> H5Dataset {
    ds(
        name,
        int(8, true),
        vec![v.len() as u64],
        Values::I64(v.to_vec()),
    )
}

fn i32s(name: &str, v: &[i32]) -> H5Dataset {
    ds(
        name,
        int(4, true),
        vec![v.len() as u64],
        Values::I32(v.to_vec()),
    )
}

fn i16s(name: &str, v: &[i16]) -> H5Dataset {
    ds(
        name,
        int(2, true),
        vec![v.len() as u64],
        Values::I16(v.to_vec()),
    )
}

fn u8s(name: &str, v: &[u8]) -> H5Dataset {
    ds(
        name,
        int(1, false),
        vec![v.len() as u64],
        Values::U8(v.to_vec()),
    )
}

fn f32s(name: &str, v: &[f32]) -> H5Dataset {
    ds(
        name,
        float(4),
        vec![v.len() as u64],
        Values::F32(v.to_vec()),
    )
}

fn f64s(name: &str, v: &[f64]) -> H5Dataset {
    ds(
        name,
        float(8),
        vec![v.len() as u64],
        Values::F64(v.to_vec()),
    )
}

fn strs(name: &str, v: &[&str]) -> H5Dataset {
    ds(
        name,
        vstr(),
        vec![v.len() as u64],
        Values::Str(v.iter().map(|s| s.to_string()).collect()),
    )
}

fn str_attr(name: &str, v: &str) -> H5Attr {
    H5Attr {
        name: name.into(),
        dtype: vstr(),
        shape: vec![1],
        values: Values::Str(vec![v.to_string()]),
    }
}

fn group(name: &str, datasets: Vec<H5Dataset>, groups: Vec<H5Group>) -> H5Group {
    H5Group {
        name: name.into(),
        attrs: Vec::new(),
        groups,
        datasets,
    }
}

/// A 2-D `[rows, 2]` u64 dataset.
fn pairs(name: &str, v: &[[u64; 2]]) -> H5Dataset {
    ds(
        name,
        int(8, false),
        vec![v.len() as u64, 2],
        Values::U64(v.iter().flat_map(|p| p.iter().copied()).collect()),
    )
}

/// SONATA CSR indices of `ids` (edge rows) keyed by node id.
fn index_group(name: &str, ids: &[u64], n_nodes: u64) -> H5Group {
    let mut node_to_ranges = Vec::new();
    let mut range_to_edge = Vec::new();
    for node in 0..n_nodes {
        let start = range_to_edge.len() as u64;
        let mut rows: Vec<u64> = (0..ids.len() as u64)
            .filter(|&r| ids[r as usize] == node)
            .collect();
        rows.sort_unstable();
        let mut k = 0;
        while k < rows.len() {
            let a = rows[k];
            let mut b = a + 1;
            k += 1;
            while k < rows.len() && rows[k] == b {
                b += 1;
                k += 1;
            }
            range_to_edge.push([a, b]);
        }
        node_to_ranges.push([start, range_to_edge.len() as u64]);
    }
    group(
        name,
        vec![
            pairs("node_id_to_ranges", &node_to_ranges),
            pairs("range_to_edge_id", &range_to_edge),
        ],
        Vec::new(),
    )
}

fn edge_population(
    name: &str,
    (src_pop, src): (&str, &[u64]),
    (tgt_pop, tgt): (&str, &[u64]),
    (n_src, n_tgt): (u64, u64),
    type_ids: &[i64],
    group_ids: &[i64],
    group_index: &[i64],
    groups: Vec<H5Group>,
) -> H5Group {
    let mut s = u64s("source_node_id", src);
    s.attrs.push(str_attr("node_population", src_pop));
    let mut t = u64s("target_node_id", tgt);
    t.attrs.push(str_attr("node_population", tgt_pop));
    let mut g = group(
        name,
        vec![
            s,
            t,
            i64s("edge_type_id", type_ids),
            i64s("edge_group_id", group_ids),
            i64s("edge_group_index", group_index),
        ],
        groups,
    );
    g.groups.push(group(
        "indices",
        Vec::new(),
        vec![
            index_group("source_to_target", src, n_src),
            index_group("target_to_source", tgt, n_tgt),
        ],
    ));
    g
}

fn root(kind: &str, pops: Vec<H5Group>) -> H5Group {
    let mut r = group("", Vec::new(), vec![group(kind, Vec::new(), pops)]);
    r.attrs.push(H5Attr {
        name: "version".into(),
        dtype: int(4, false),
        shape: vec![2],
        values: Values::U32(vec![0, 1]),
    });
    r.attrs.push(str_attr("magic", "SONATA fixture"));
    r
}

/// A typed multipolar cell (soma, three basal stems, an apical trunk that
/// forks, an axon from the soma).
pub const PYRAMIDAL_SWC: &str = "# fixture pyramidal cell\n\
# id type x y z r parent\n\
1 1 0 0 0 8 -1\n\
2 1 0 -8 0 8 1\n\
3 1 0 8 0 8 1\n\
4 3 8 0 0 1.2 1\n\
5 3 30 -5 0 0.8 4\n\
6 3 -8 0 0 1.2 1\n\
7 3 -28 -6 2 0.8 6\n\
8 3 0 0 8 1.1 1\n\
9 3 3 -4 30 0.7 8\n\
10 4 0 8 0 2.5 1\n\
11 4 0 60 0 1.5 10\n\
12 4 15 110 0 0.8 11\n\
13 4 -15 112 0 0.8 11\n\
14 2 0 -8 0 0.6 1\n\
15 2 0 -30 0 0.5 14\n\
16 2 10 -90 0 0.4 15\n\
17 2 -10 -95 0 0.4 15\n";

/// A stellate cell: four short dendrite stems and an axon.
pub const STELLATE_SWC: &str = "# fixture stellate cell\n\
1 1 0 0 0 6 -1\n\
2 3 6 0 0 1 1\n\
3 3 25 3 0 0.6 2\n\
4 3 -6 0 0 1 1\n\
5 3 -24 -2 0 0.6 4\n\
6 3 0 6 0 1 1\n\
7 3 2 26 0 0.6 6\n\
8 3 0 0 6 1 1\n\
9 3 1 2 24 0.6 8\n\
10 2 0 -6 0 0.5 1\n\
11 2 0 -70 0 0.4 10\n";

/// A fly local neuron in Neurolucida ASC: soma contour, one primary
/// neurite (typed as dendrite, as tracings of fly cells often are) that
/// forks into two arbors, a marker and a spine.
pub const FLY_ASC: &str = r#"; fixture fly local neuron
("CellBody" (Color Red) (CellBody) (0 0 0 2) (2 0 0 2) (2 2 0 2) (0 2 0 2))
( (Color Yellow) (Dendrite)
  (1 2 0 0.8) (1 15 0 0.7) (1 30 0 0.6) (1 45 0 0.6)
  (Dot (Color White) (Name "presyn") (1 40 0 0.5))
  ( (5 55 0 0.4) (15 70 0 0.3) (25 82 0 0.3) Normal
  | (-3 55 0 0.4) (-14 72 0 0.3) (-26 85 1 0.3) <(-20 78 1 0.2)> Normal
  )
)
"#;

/// A fly unipolar cell in H5v1, untyped as in published fly skeletons
/// (every neurite section is "basal"): soma in the rind, one primary
/// neurite of 40 um, then two arbors of more than 10 um each. Carries
/// mitochondria, endoplasmic reticulum and metadata.
fn fly_unipolar_h5() -> H5Group {
    let pts: Vec<[f32; 4]> = vec![
        // soma (single point, radius 3 um -> diameter 6)
        [0.0, 0.0, 0.0, 6.0],
        // primary neurite (section 1)
        [0.0, 3.0, 0.0, 1.0],
        [0.0, 20.0, 0.0, 0.9],
        [0.0, 43.0, 0.0, 0.8],
        // arbor A (section 2): 30 um
        [0.0, 43.0, 0.0, 0.6],
        [10.0, 60.0, 0.0, 0.5],
        [20.0, 70.0, 0.0, 0.4],
        // arbor B (section 3): 25 um, then a twig (section 4)
        [0.0, 43.0, 0.0, 0.6],
        [-12.0, 58.0, 0.0, 0.5],
        [-20.0, 64.0, 0.0, 0.4],
        [-20.0, 64.0, 0.0, 0.3],
        [-24.0, 69.0, 1.0, 0.3],
    ];
    let structure: Vec<[i32; 3]> = vec![[0, 1, -1], [1, 3, 0], [4, 3, 1], [7, 3, 1], [10, 3, 3]];
    let mut g = group(
        "",
        vec![
            ds(
                "points",
                float(4),
                vec![pts.len() as u64, 4],
                Values::F32(pts.iter().flat_map(|p| p.iter().copied()).collect()),
            ),
            ds(
                "structure",
                int(4, true),
                vec![structure.len() as u64, 3],
                Values::I32(structure.iter().flat_map(|p| p.iter().copied()).collect()),
            ),
        ],
        Vec::new(),
    );
    let mut meta = group("metadata", Vec::new(), Vec::new());
    meta.attrs.push(H5Attr {
        name: "version".into(),
        dtype: int(4, false),
        shape: vec![2],
        values: Values::U32(vec![1, 3]),
    });
    meta.attrs.push(str_attr("cell_family", "NEURON"));
    // hdf5-writer cannot write an empty group: metadata carries a marker.
    meta.datasets.push(u8s("fixture", &[1]));
    g.groups.push(meta);
    let mito = group(
        "mitochondria",
        vec![
            ds(
                "points",
                float(4),
                vec![3, 3],
                Values::F32(vec![1.0, 0.2, 0.3, 1.0, 0.6, 0.35, 2.0, 0.5, 0.25]),
            ),
            ds(
                "structure",
                int(4, true),
                vec![2, 2],
                Values::I32(vec![0, -1, 2, 0]),
            ),
        ],
        Vec::new(),
    );
    let er = group(
        "endoplasmic_reticulum",
        vec![
            u32s("section_index", &[1, 2]),
            f32s("volume", &[2.5, 1.25]),
            f32s("surface_area", &[12.0, 6.5]),
            u32s("filament_count", &[3, 2]),
        ],
        Vec::new(),
    );
    g.groups
        .push(group("organelles", Vec::new(), vec![mito, er]));
    g
}

fn u32s(name: &str, v: &[u32]) -> H5Dataset {
    ds(
        name,
        int(4, false),
        vec![v.len() as u64],
        Values::U32(v.to_vec()),
    )
}

/// Write the fixture into `dir` (created if missing); returns the circuit
/// configuration's path.
pub fn write(dir: &Path) -> Result<PathBuf> {
    let net = dir.join("network");
    for d in [
        "network",
        "morphologies",
        "morph_asc",
        "morph_h5",
        "emodels",
        "point_neuron_models",
        "synaptic_models",
        "mod",
    ] {
        std::fs::create_dir_all(dir.join(d))?;
    }

    // ----------------------------------------------------------- nodes
    // cortex: three biophysical cells (group 0) and two point cells
    // (group 1); mtype is an @library enumeration.
    let mut g0 = group(
        "0",
        vec![
            f32s("x", &[0.0, 40.0, 80.0]),
            f32s("y", &[-500.0, -510.0, -300.0]),
            f32s("z", &[0.0, 10.0, 5.0]),
            f64s("rotation_angle_yaxis", &[0.1, f64::NAN, -0.4]),
            u8s("mtype", &[0, 0, 1]),
            strs("etype", &["cADpyr", "cADpyr", "dSTUT"]),
            strs("morphology", &["pyr_a", "pyr_a", "stellate_c"]),
            strs("model_template", &["hoc:cADpyr", "hoc:cADpyr", "hoc:dSTUT"]),
            strs("synapse_class", &["EXC", "EXC", "INH"]),
        ],
        vec![
            group(
                "@library",
                vec![strs("mtype", &["L5_TPC", "L4_SBC"])],
                Vec::new(),
            ),
            group(
                "dynamics_params",
                vec![
                    f32s("threshold_current", &[0.31, 0.29, 0.12]),
                    f32s("holding_current", &[-0.05, -0.04, -0.02]),
                    f32s("input_resistance", &[95.0, 101.0, 310.0]),
                ],
                Vec::new(),
            ),
        ],
    );
    g0.attrs.push(str_attr("note", "biophysical cells"));
    let g1 = group(
        "1",
        vec![
            f32s("x", &[20.0, 60.0]),
            f32s("y", &[-450.0, -420.0]),
            f32s("z", &[2.0, -3.0]),
            f64s("tau_m", &[20.0, 10.0]),
        ],
        Vec::new(),
    );
    let cortex = group(
        "cortex",
        vec![
            i64s("node_type_id", &[100, 100, 101, 102, 103]),
            i64s("node_group_id", &[0, 0, 0, 1, 1]),
            i64s("node_group_index", &[0, 1, 2, 0, 1]),
        ],
        vec![g0, g1],
    );
    let fly = group(
        "fly",
        vec![
            i64s("node_type_id", &[300, 301]),
            i64s("node_group_id", &[0, 0]),
            i64s("node_group_index", &[0, 1]),
        ],
        vec![group(
            "0",
            vec![
                f32s("x", &[300.0, 320.0]),
                f32s("y", &[0.0, 15.0]),
                f32s("z", &[0.0, 0.0]),
                strs("morphology", &["fly_uni", "fly_lpn"]),
                strs("cell_type", &["LN_fixture", "LPN_fixture"]),
                strs("consensus_nt", &["acetylcholine", "gaba"]),
                strs("soma_kind", &["janelia", "janelia"]),
            ],
            Vec::new(),
        )],
    );
    write_file(
        &net.join("cortex_nodes.h5"),
        &root("nodes", vec![cortex, fly]),
    )?;
    let input = group(
        "input",
        vec![
            i64s("node_type_id", &[200, 200, 200]),
            i64s("node_group_id", &[0, 0, 0]),
            i64s("node_group_index", &[0, 1, 2]),
        ],
        vec![group(
            "0",
            vec![f32s("rate_hz", &[5.0, 10.0, 20.0])],
            Vec::new(),
        )],
    );
    write_file(&net.join("input_nodes.h5"), &root("nodes", vec![input]))?;
    std::fs::write(
        net.join("cortex_node_types.csv"),
        "node_type_id model_type model_template dynamics_params pop_name ei\n\
         100 biophysical NONE NONE L5_pyr e\n\
         101 biophysical NONE NONE L4_sbc i\n\
         102 point_process nest:iaf_psc_alpha lif_exc.json lif_e e\n\
         103 point_process nest:iaf_psc_alpha lif_inh.json lif_i i\n\
         300 biophysical hoc:fly_ais_stub NONE fly_ln e\n\
         301 biophysical hoc:fly_ais_stub NONE fly_lpn i\n",
    )?;
    std::fs::write(
        net.join("input_node_types.csv"),
        "node_type_id model_type pop_name\n200 virtual thalamus\n",
    )?;

    // ----------------------------------------------------------- edges
    // cortex -> cortex (and fly): group 0 onto biophysical targets
    // (sections, conductance, Tsodyks-Markram STP), group 1 onto point
    // targets (syn_weight). Rows are sorted by target, as SONATA tools
    // write them.
    let src: Vec<u64> = vec![1, 2, 3, 0, 2, 4, 0, 1, 0];
    let tgt: Vec<u64> = vec![0, 0, 0, 1, 1, 1, 2, 3, 4];
    let types: Vec<i64> = vec![1000, 1001, 1000, 1000, 1001, 1001, 1000, 1000, 1000];
    let gid: Vec<i64> = vec![0, 0, 0, 0, 0, 0, 0, 1, 1];
    let gidx: Vec<i64> = vec![0, 1, 2, 3, 4, 5, 6, 0, 1];
    let e0 = group(
        "0",
        vec![
            i64s("afferent_section_id", &[3, 1, 5, 2, 4, 1, 2]),
            f32s("afferent_section_pos", &[0.5, 0.2, 0.9, 0.4, 0.7, 0.1, 0.3]),
            i16s("afferent_section_type", &[3, 3, 4, 3, 4, 1, 3]),
            // Placement as BBP circuits store it: segment and offset within
            // the section, the contact's centre on the section's axis and
            // its point on the membrane (um, float32), for both sides.
            // Values are not round in binary, so a lossy path shows.
            i64s("afferent_segment_id", &[0, 2, 7, 1, 3, 0, 4]),
            f32s(
                "afferent_segment_offset",
                &[0.25, 1.7, 0.0, 2.9, 0.3, 0.11, 3.3],
            ),
            f32s(
                "afferent_center_x",
                &[101.37, -12.5, 33.333, 7.1, -88.06, 0.1, 64.2],
            ),
            f32s(
                "afferent_center_y",
                &[-20.9, 405.11, 13.7, -3.3, 0.7, 250.05, -9.9],
            ),
            f32s(
                "afferent_center_z",
                &[5.5, -6.1, 77.77, 1.0e-3, 12.4, -0.3, 8.8],
            ),
            f32s(
                "afferent_surface_x",
                &[101.62, -12.31, 33.61, 7.35, -87.8, 0.43, 64.49],
            ),
            f32s(
                "afferent_surface_y",
                &[-20.71, 405.3, 13.92, -3.05, 0.94, 250.3, -9.66],
            ),
            f32s(
                "afferent_surface_z",
                &[5.71, -5.88, 77.99, 0.21, 12.63, -0.07, 9.03],
            ),
            i64s("efferent_section_id", &[1, 1, 2, 1, 3, 2, 1]),
            f32s(
                "efferent_section_pos",
                &[0.61, 0.07, 0.33, 0.95, 0.5, 0.42, 0.18],
            ),
            i64s("efferent_segment_id", &[2, 0, 1, 5, 2, 3, 0]),
            f32s(
                "efferent_segment_offset",
                &[0.9, 0.05, 1.25, 0.6, 2.2, 0.77, 0.01],
            ),
            f32s(
                "efferent_center_x",
                &[101.1, -12.8, 33.1, 6.9, -88.3, -0.2, 63.9],
            ),
            f32s(
                "efferent_center_y",
                &[-21.2, 404.8, 13.4, -3.6, 0.4, 249.8, -10.2],
            ),
            f32s(
                "efferent_center_z",
                &[5.3, -6.4, 77.5, -0.2, 12.1, -0.6, 8.5],
            ),
            f32s(
                "efferent_surface_x",
                &[101.21, -12.69, 33.22, 7.01, -88.19, -0.09, 64.01],
            ),
            f32s(
                "efferent_surface_y",
                &[-21.09, 404.91, 13.51, -3.49, 0.51, 249.91, -10.09],
            ),
            f32s(
                "efferent_surface_z",
                &[5.41, -6.29, 77.61, -0.09, 12.21, -0.49, 8.61],
            ),
            f32s("conductance", &[0.8, 1.4, 0.6, 0.9, 1.1, 2.0, 0.7]),
            f32s("u_syn", &[0.5, 0.25, 0.48, 0.52, 0.3, 0.2, 0.5]),
            f32s(
                "depression_time",
                &[670.0, 700.0, 650.0, 690.0, 720.0, 710.0, 680.0],
            ),
            f32s(
                "facilitation_time",
                &[17.0, 21.0, 15.0, 19.0, 20.0, 22.0, 18.0],
            ),
            f32s("decay_time", &[1.7, 8.3, 1.8, 1.7, 8.0, 8.5, 1.75]),
            f32s("delay", &[1.2, 0.9, f32::NAN, 1.5, 1.1, 0.8, 2.0]),
            i64s("syn_type_id", &[120, 5, 115, 121, 6, 7, 119]),
            i32s("n_rrp_vesicles", &[2, 1, 3, 2, 1, 1, 2]),
            u64s("nsyns", &[4, 2, 1, 3, 5, 2, 6]),
        ],
        Vec::new(),
    );
    let e1 = group(
        "1",
        vec![f64s("syn_weight", &[2.5, 1.75]), f64s("delay", &[1.0, 1.5])],
        Vec::new(),
    );
    let cc = edge_population(
        "cortex__cortex",
        ("cortex", &src),
        ("cortex", &tgt),
        (5, 5),
        &types,
        &gid,
        &gidx,
        vec![e0, e1],
    );
    // fly -> fly and cortex -> fly (one chemical population per pair).
    let ff = edge_population(
        "fly__fly",
        ("fly", &[0, 1, 0]),
        ("fly", &[1, 0, 1]),
        (2, 2),
        &[1002, 1003, 1002],
        &[0, 0, 0],
        &[0, 1, 2],
        vec![group(
            "0",
            vec![
                f32s("conductance", &[0.1, 0.1, 0.1]),
                i64s("syn_type_id", &[100, 0, 100]),
                u32s("syn_count", &[2, 1, 2]),
                f32s("delay", &[0.5, 0.5, 0.6]),
                i16s("afferent_section_type", &[3, 3, 3]),
            ],
            Vec::new(),
        )],
    );
    write_file(&net.join("local_edges.h5"), &root("edges", vec![cc, ff]))?;
    let ic = edge_population(
        "input__cortex",
        ("input", &[0, 1, 2, 2]),
        ("cortex", &[0, 1, 2, 3]),
        (3, 5),
        &[1004, 1004, 1004, 1004],
        &[0, 0, 0, 0],
        &[0, 1, 2, 3],
        vec![group(
            "0",
            vec![
                f64s("syn_weight", &[3.0, 3.0, 2.0, 4.0]),
                f64s("delay", &[2.0, 2.0, 2.0, 1.0]),
                i64s("afferent_section_id", &[2, 2, 1, 0]),
            ],
            Vec::new(),
        )],
    );
    write_file(&net.join("input_edges.h5"), &root("edges", vec![ic]))?;
    let gj = edge_population(
        "cortex__cortex__electrical",
        ("cortex", &[0, 1]),
        ("cortex", &[1, 0]),
        (5, 5),
        &[1005, 1005],
        &[0, 0],
        &[0, 1],
        vec![group(
            "0",
            vec![
                f32s("conductance", &[0.2, 0.2]),
                i64s("efferent_junction_id", &[0, 1]),
                i64s("afferent_junction_id", &[1, 0]),
            ],
            Vec::new(),
        )],
    );
    write_file(&net.join("gap_edges.h5"), &root("edges", vec![gj]))?;
    std::fs::write(
        net.join("edge_types.csv"),
        "edge_type_id model_template dynamics_params syn_weight\n\
         1000 Exp2Syn AMPA_ExcToExc.json 1.0\n\
         1001 Exp2Syn GABA_InhToExc.json -1.0\n\
         1002 Exp2Syn AMPA_ExcToExc.json NONE\n\
         1003 Exp2Syn GABA_InhToExc.json NONE\n\
         1004 static_synapse instantaneousExc.json NONE\n\
         1005 Gap NONE NONE\n",
    )?;

    // ------------------------------------------------------ components
    std::fs::write(dir.join("morphologies/pyr_a.swc"), PYRAMIDAL_SWC.as_bytes())?;
    std::fs::write(
        dir.join("morphologies/stellate_c.swc"),
        STELLATE_SWC.as_bytes(),
    )?;
    std::fs::write(dir.join("morph_asc/fly_lpn.asc"), FLY_ASC.as_bytes())?;
    write_file(&dir.join("morph_h5/fly_uni.h5"), &fly_unipolar_h5())?;
    std::fs::write(
        dir.join("emodels/cADpyr.hoc"),
        "// fixture template\nbegintemplate cADpyr\nendtemplate cADpyr\n",
    )?;
    std::fs::write(
        dir.join("emodels/fly_ais_stub.hoc"),
        "// fixture fly template (BluePyOpt layout)\nbegintemplate fly_ais_stub\n\
         proc insertChannel() {\n  forsec this.all {\n    insert pas\n  }\n\
         \x20 forsec this.axonal {\n    insert NaT_fly\n    insert Kdr_fly\n  }\n}\n\
         proc biophys() {\n  forsec CellRef.all {\n    cm = 0.8\n    e_pas = -60\n  }\n\
         \x20 forsec CellRef.axonal {\n    gbar_NaT_fly = 0.1\n    ena = 45\n  }\n}\n\
         endtemplate fly_ais_stub\n",
    )?;
    std::fs::write(
        dir.join("mod/NaT_fly.mod"),
        "NEURON { SUFFIX NaT_fly }\nPARAMETER { gbar = 0.1 (S/cm2) }\n",
    )?;
    let write_json = |p: PathBuf, v: serde_json::Value| -> Result<()> {
        std::fs::write(p, serde_json::to_string_pretty(&v)?)?;
        Ok(())
    };
    write_json(
        dir.join("point_neuron_models/lif_exc.json"),
        json!({"tau_m": 20.0, "C_m": 250.0, "V_th": -50.0, "V_reset": -65.0, "E_L": -70.0, "t_ref": 2.0}),
    )?;
    write_json(
        dir.join("point_neuron_models/lif_inh.json"),
        json!({"tau_m": 10.0, "C_m": 200.0, "V_th": -52.0, "V_reset": -67.0, "E_L": -70.0, "t_ref": 1.0}),
    )?;
    write_json(
        dir.join("synaptic_models/AMPA_ExcToExc.json"),
        json!({"level_of_detail": "exp2syn", "tau1": 0.2, "tau2": 1.7, "erev": 0.0}),
    )?;
    write_json(
        dir.join("synaptic_models/GABA_InhToExc.json"),
        json!({"level_of_detail": "exp2syn", "tau1": 0.5, "tau2": 8.3, "erev": -80.0}),
    )?;
    write_json(
        dir.join("synaptic_models/instantaneousExc.json"),
        json!({"level_of_detail": "instantaneous", "sign": 1}),
    )?;

    // -------------------------------------------------- node sets, config
    write_json(
        dir.join("node_sets.json"),
        json!({
            "Layer5": {"mtype": "L5_TPC"},
            "pyr": {"population": "cortex", "node_id": [0, 1]},
            "point": {"population": "cortex", "model_type": "point_process"},
            "fly_all": {"population": "fly"},
            "inputs": {"population": "input"},
            "inh": {"ei": "i"},
            "core": ["pyr", "fly_all"],
        }),
    )?;
    write_json(
        dir.join("provenance.json"),
        json!({"generator": "aarnn-sonata fixture", "licence": "MIT"}),
    )?;
    let config = json!({
        "version": 2,
        "manifest": {"$BASE_DIR": ".", "$NETWORK_DIR": "$BASE_DIR/network"},
        "metadata": {"status": "fixture", "species": "mixed"},
        "node_sets_file": "$BASE_DIR/node_sets.json",
        "components": {
            "morphologies_dir": "$BASE_DIR/morphologies",
            "biophysical_neuron_models_dir": "$BASE_DIR/emodels",
            "point_neuron_models_dir": "$BASE_DIR/point_neuron_models",
            "synaptic_models_dir": "$BASE_DIR/synaptic_models",
            "mechanisms_dir": "$BASE_DIR/mod"
        },
        "networks": {
            "nodes": [
                {
                    "nodes_file": "$NETWORK_DIR/cortex_nodes.h5",
                    "node_types_file": "$NETWORK_DIR/cortex_node_types.csv",
                    "populations": {
                        "cortex": {"type": "biophysical"},
                        "fly": {
                            "type": "biophysical",
                            "alternate_morphologies": {
                                "h5v1": "$BASE_DIR/morph_h5",
                                "neurolucida-asc": "$BASE_DIR/morph_asc"
                            }
                        }
                    }
                },
                {
                    "nodes_file": "$NETWORK_DIR/input_nodes.h5",
                    "node_types_file": "$NETWORK_DIR/input_node_types.csv",
                    "populations": {"input": {"type": "virtual"}}
                }
            ],
            "edges": [
                {
                    "edges_file": "$NETWORK_DIR/local_edges.h5",
                    "edge_types_file": "$NETWORK_DIR/edge_types.csv",
                    "populations": {
                        "cortex__cortex": {"type": "chemical"},
                        "fly__fly": {"type": "chemical"}
                    }
                },
                {
                    "edges_file": "$NETWORK_DIR/input_edges.h5",
                    "edge_types_file": "$NETWORK_DIR/edge_types.csv",
                    "populations": {"input__cortex": {"type": "chemical"}}
                },
                {
                    "edges_file": "$NETWORK_DIR/gap_edges.h5",
                    "edge_types_file": "$NETWORK_DIR/edge_types.csv",
                    "populations": {"cortex__cortex__electrical": {"type": "electrical"}}
                }
            ]
        }
    });
    let path = dir.join("circuit_config.json");
    write_json(path.clone(), config)?;
    Ok(path)
}
