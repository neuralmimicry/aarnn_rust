// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Embody: put a network in a body. This is the one Embody planner; the
//! binding check here is what the Embody workflow, the GUIs and MCP use.
//!
//! The bodies are the repository's embodiment registry
//! (`sim/content/embodiments/generated/registry.generated.json`, the same
//! profiles `scripts/robot_profiles.py` reads), each body's record
//! (`generated/<id>.json`: named sensors and motors, the 2 ms clock and the
//! model and IO digests) and the per-engine assets: MuJoCo MJCF, Isaac USD,
//! Webots worlds, and the record the Unreal and Unity factories build
//! from. The real Freenove hexapod is listed for the hexapod body.
//!
//! [`binding_check`] matches a network's labelled sensory and output cells
//! to the body's sensor and motor names (the rules of
//! `aarnn_embodiment::aer::Binding`: names, the 2 ms clock, digests, a
//! blocked controller transfer) and gives every channel its provenance on
//! the chosen engine: real, estimated (e.g. an efference copy) or
//! unavailable. Moving a network between engines has no passing
//! acceptance check yet, so every engine is reported as untested for
//! portability, with its acceptance-matrix status where one exists.
//!
//! Only local files are read. Launching is planned work
//! (`docs/execplans/neuro-explorer.md`, "Embody").

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::network::{NodeTable, Population};

/// Engines a body can run in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Webots,
    Mujoco,
    Unreal,
    Unity,
    Isaac,
    /// The physical Freenove hexapod robot.
    FreenoveHexapod,
}

impl Engine {
    pub const ALL: [Engine; 6] = [
        Engine::Webots,
        Engine::Mujoco,
        Engine::Unreal,
        Engine::Unity,
        Engine::Isaac,
        Engine::FreenoveHexapod,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Engine::Webots => "Webots",
            Engine::Mujoco => "MuJoCo",
            Engine::Unreal => "Unreal (Chaos)",
            Engine::Unity => "Unity",
            Engine::Isaac => "Isaac Sim",
            Engine::FreenoveHexapod => "Freenove hexapod (real robot)",
        }
    }

    /// Column of the body x engine acceptance matrix.
    fn matrix_column(self) -> &'static str {
        match self {
            Engine::Webots => "webots",
            Engine::Mujoco => "mujoco",
            Engine::Unreal => "unreal",
            Engine::Unity => "unity",
            Engine::Isaac => "isaacsim",
            Engine::FreenoveHexapod => "hardware",
        }
    }

    pub fn from_key(s: &str) -> Option<Engine> {
        Engine::ALL.into_iter().find(|e| {
            serde_json::to_value(e)
                .ok()
                .and_then(|v| v.as_str().map(|k| k == s))
                .unwrap_or(false)
        })
    }
}

/// One engine for one body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EngineOption {
    pub engine: Engine,
    pub title: String,
    /// Whether the body's asset for this engine is present.
    pub available: bool,
    /// Asset path relative to the embodiment folder.
    pub asset: Option<String>,
    pub note: String,
    /// Today's launcher for this body (it runs the body's own network).
    pub launcher: Option<String>,
    /// Status in the body x engine acceptance matrix (`pass`, `fail`,
    /// `blocked`, `not_run`), when the body is in it.
    pub acceptance: Option<String>,
    /// Portability of a network to this engine: `untested` until a
    /// portability check exists.
    pub portability: String,
}

/// A body from the registry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Embodiment {
    pub id: String,
    pub aliases: Vec<String>,
    /// Sensor channels (network inputs) and motor channels (outputs) of
    /// the registry profile.
    pub sensory: u64,
    pub output: u64,
    /// One of the six original trained profiles.
    pub legacy: bool,
    /// The body record (relative to the embodiment folder).
    pub record: Option<String>,
    pub engines: Vec<EngineOption>,
}

/// How a network's channel counts compare with a body's (a quick badge;
/// [`binding_check`] is the real check).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IoFit {
    pub network_inputs: u64,
    pub network_outputs: u64,
    pub body_sensors: u64,
    pub body_motors: u64,
    /// Equal counts (not a binding: names are checked by `binding_check`).
    pub direct: bool,
    pub note: String,
}

/// Where a channel's value comes from on the chosen engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelSource {
    /// Measured (by the engine's physics, or by a real sensor).
    Real,
    /// Estimated, not measured (e.g. a joint angle from the commanded
    /// servo position: an efference copy).
    Estimated,
    /// No source on this engine.
    Unavailable,
}

/// How a channel was bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelMatch {
    /// The network cell's label is the body channel's name.
    Label,
    /// Unlabelled network: bound by position only (unverified).
    Position,
    /// A body channel no network cell is bound to.
    UnmatchedBody,
    /// A network cell no body channel matches.
    UnmatchedNetwork,
}

/// One sensor or motor channel of a binding.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelBinding {
    /// Body channel name (record sensor or output name).
    pub body: Option<String>,
    /// Network cell label (or `#index` when unlabelled).
    pub network: Option<String>,
    /// Record kind (`legacy-angle`, `range_ray`, ...); motors: `motor`.
    pub kind: String,
    pub matched: ChannelMatch,
    pub source: ChannelSource,
    pub note: String,
}

/// Counts of a binding, per direction.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    pub body_channels: usize,
    pub network_channels: usize,
    pub matched: usize,
    pub positional: usize,
    pub unmatched_body: usize,
    pub unmatched_network: usize,
    /// Of the bound channels: measured, estimated and unavailable.
    pub real: usize,
    pub estimated: usize,
    pub unavailable: usize,
}

/// The network side of a binding.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NetworkIo {
    pub name: String,
    /// Labels of the sensory and output cells, in order (`None` when a
    /// cell has no label).
    pub sensory: Vec<Option<String>>,
    pub outputs: Vec<Option<String>>,
    /// Network step (ms), when known.
    pub dt_ms: Option<f64>,
    /// IO digest of the body this network was trained for, when pinned.
    pub pinned_io_digest: Option<String>,
}

/// Result of checking a network against a body on an engine.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BindingCheck {
    pub network: String,
    pub body: String,
    pub engine: Engine,
    pub sensors: Vec<ChannelBinding>,
    pub motors: Vec<ChannelBinding>,
    pub sensor_coverage: Coverage,
    pub motor_coverage: Coverage,
    /// Body frame clock (µs); the AER contract is 2000.
    pub body_dt_us: u64,
    pub network_dt_ms: Option<f64>,
    pub clock_ok: bool,
    pub clock_note: String,
    pub model_digest: String,
    pub io_digest: String,
    /// `Some(false)` when the network is pinned to another IO digest.
    pub digest_ok: Option<bool>,
    pub digest_note: String,
    pub controller_transfer: Option<String>,
    pub transfer_blocked: bool,
    pub acceptance: Option<String>,
    pub portability: String,
    /// Plain-language summary, e.g. "34 of 34 sensors and 18 of 18 motors
    /// label-matched; 24 sensors estimated or unavailable on this engine".
    pub summary: String,
    /// Every network channel label-matched, clock and digests fine,
    /// transfer not blocked. Not a claim that the network will work.
    pub bindable: bool,
    pub problems: Vec<String>,
    /// For a converted SONATA circuit: which of the body's channels the
    /// conversion bound to cells (by annotation). The network's layers
    /// carry the body's channel names whatever the cells, so a channel can
    /// be label-matched here and still have no cell behind it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_binding: Option<CellBinding>,
}

/// The body binding a SONATA conversion made: body channels with cells
/// behind them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CellBinding {
    /// Embodiment profile the conversion bound.
    pub profile: String,
    pub inputs_matched: u64,
    pub inputs: u64,
    pub outputs_matched: u64,
    pub outputs: u64,
    /// Body channels no cell was bound to (silent inputs, undriven motors).
    pub unmatched_inputs: Vec<String>,
    pub unmatched_outputs: Vec<String>,
    /// Virtual (input) cells bound to no channel; they leave the network.
    pub virtual_cells_unbound: u64,
    pub summary: String,
}

impl CellBinding {
    /// From a conversion report's `body_binding` (none without one).
    pub fn from_report(body_binding: &Value) -> Option<Self> {
        if !body_binding.is_object() {
            return None;
        }
        let names = |v: &Value| -> Vec<String> {
            v.as_array()
                .map(|a| {
                    a.iter()
                        .map(|x| match x {
                            Value::String(s) => s.clone(),
                            other => other
                                .get("label")
                                .and_then(Value::as_str)
                                .map(str::to_string)
                                .unwrap_or_else(|| other.to_string()),
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        let i = &body_binding["inputs"];
        let o = &body_binding["outputs"];
        let mut c = CellBinding {
            profile: body_binding["profile"].as_str().unwrap_or("").to_string(),
            inputs_matched: n(&i["matched"]),
            inputs: n(&i["channels"]),
            outputs_matched: n(&o["matched"]),
            outputs: n(&o["channels"]),
            unmatched_inputs: names(&i["unmatched"]),
            unmatched_outputs: names(&o["unmatched"]),
            virtual_cells_unbound: n(&body_binding["virtual_cells_unbound"]),
            summary: String::new(),
        };
        c.summary = format!(
            "cells bound to {} of {} sensor channels and {} of {} motor channels",
            c.inputs_matched, c.inputs, c.outputs_matched, c.outputs
        );
        if c.outputs_matched == 0 && c.outputs > 0 {
            c.summary
                .push_str("; no motor channel has a cell behind it, so the body will not move");
        }
        Some(c)
    }

    /// Attach to a check of the same body; a conversion bound to another
    /// body is reported as a problem instead.
    pub fn attach(self, check: &mut BindingCheck) {
        if !self.profile.is_empty() && self.profile != check.body {
            check.problems.push(format!(
                "this network was converted for the body {:?}, not {:?}: its layers follow that body's channels",
                self.profile, check.body
            ));
            check.bindable = false;
        } else {
            check.summary = format!("{}; {}", check.summary, self.summary);
        }
        check.cell_binding = Some(self);
    }
}

const LEGACY: [&str; 6] = [
    "celegans",
    "drosophila_banc",
    "drosophila_fafb",
    "hexapod",
    "nao",
    "zebrafish",
];

/// The AER frame clock every body record must use (µs).
pub const FRAME_US: u64 = 2000;

const PORTABILITY_NOTE: &str = "untested: no check yet shows a network moving between engines";

/// The embodiment folder: `AARNN_EMBODIMENTS_DIR`, else
/// `<AARNN_REPO_ROOT>/sim/content/embodiments`, else the working
/// directory's, else the source tree's.
pub fn embodiments_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("AARNN_EMBODIMENTS_DIR") {
        return PathBuf::from(d);
    }
    let rel = Path::new("sim").join("content").join("embodiments");
    if let Some(r) = std::env::var_os("AARNN_REPO_ROOT") {
        return PathBuf::from(r).join(&rel);
    }
    let cwd = PathBuf::from(".").join(&rel);
    if cwd.join("generated").is_dir() {
        return cwd;
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn plain_name(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && !s.contains("..")
}

/// The body x engine acceptance matrix (`qa/fixtures/lec-crow/CURRENT.md`
/// of the repository holding `dir`): profile -> column -> status.
fn acceptance_matrix(dir: &Path) -> HashMap<String, HashMap<String, String>> {
    let path = dir.ancestors().nth(3).map(|root| {
        root.join("qa")
            .join("fixtures")
            .join("lec-crow")
            .join("CURRENT.md")
    });
    let Some(text) = path.and_then(|p| std::fs::read_to_string(p).ok()) else {
        return HashMap::new();
    };
    let cells = |l: &str| -> Vec<String> {
        l.trim()
            .trim_matches('|')
            .split('|')
            .map(|c| c.trim().to_string())
            .collect()
    };
    let mut header: Option<Vec<String>> = None;
    let mut out = HashMap::new();
    for line in text.lines() {
        if !line.trim_start().starts_with('|') {
            header = None;
            continue;
        }
        let c = cells(line);
        if c.first().is_some_and(|f| f.eq_ignore_ascii_case("profile")) {
            header = Some(c);
            continue;
        }
        let Some(h) = &header else { continue };
        if c.iter().all(|x| x.chars().all(|ch| ch == '-' || ch == ':')) {
            continue;
        }
        let row: HashMap<String, String> =
            h.iter().cloned().zip(c.iter().cloned()).skip(1).collect();
        if let Some(id) = c.first() {
            out.insert(id.clone(), row);
        }
    }
    out
}

/// Bodies in the registry under `dir`, with their engines. Empty when the
/// registry is absent (e.g. a container without the simulation content).
pub fn embodiments(dir: &Path) -> Vec<Embodiment> {
    let gen_dir = dir.join("generated");
    let Ok(raw) = std::fs::read_to_string(gen_dir.join("registry.generated.json")) else {
        return Vec::new();
    };
    let Ok(reg) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let matrix = acceptance_matrix(dir);
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let mut out: Vec<Embodiment> = reg
        .get("profiles")
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|p| {
            let id = s(p, "id");
            // Ids name files: refuse anything that is not a plain name.
            if !plain_name(&id) || id.contains('.') {
                return None;
            }
            let file = |name: String| -> Option<String> {
                (plain_name(&name) && gen_dir.join(&name).is_file()).then(|| format!("generated/{name}"))
            };
            let record = file(s(p, "record"));
            let mjcf = file(s(p, "model"));
            let usd = file(format!("{id}.usda"));
            let wbt = format!("webots/{id}.wbt");
            let wbt = dir.join(&wbt).is_file().then_some(wbt);
            let row = matrix.get(&id);
            let option = |engine: Engine, asset: Option<String>, note: &str, launcher: Option<String>| EngineOption {
                engine,
                title: engine.title().into(),
                available: asset.is_some(),
                asset,
                note: note.into(),
                launcher,
                acceptance: row.and_then(|r| r.get(engine.matrix_column())).cloned(),
                portability: "untested".into(),
            };
            let mut engines = vec![
                option(
                    Engine::Webots,
                    wbt,
                    "native Rust Webots controller",
                    Some(format!("./run_webot.sh --robots {id}=1")),
                ),
                option(
                    Engine::Mujoco,
                    mjcf,
                    "native Rust MuJoCo viewer",
                    Some(format!("scripts/run_sim.sh --sim mujoco --robots {id}=1")),
                ),
                option(
                    Engine::Unreal,
                    record.clone(),
                    "native Chaos factory from the body record; some bodies still need contact calibration",
                    None,
                ),
                option(
                    Engine::Unity,
                    record.clone(),
                    "native factory and Rust ABI bindings; needs a Unity Editor",
                    None,
                ),
                option(Engine::Isaac, usd, "offline USD articulation; needs an Isaac runtime", None),
            ];
            if id == "hexapod" {
                // Owner decision D9: the simulated twin takes the real
                // kit's geometry, so simulator runs match the robot.
                for e in engines.iter_mut() {
                    e.note.push_str(
                        "; the hexapod twin is moving to the Freenove FNK0052 geometry (D9)",
                    );
                }
                let mut real = option(
                    Engine::FreenoveHexapod,
                    None,
                    "real-robot bridge in progress; joint angles are labelled efference-copy estimates and foot contacts are unavailable until foot switches are fitted (owner decision D3); arming happens only on the robot itself (D2)",
                    None,
                );
                // Listed for planning: the binding check works from the
                // body record even though no driver exists yet.
                real.asset = record.clone();
                engines.push(real);
            }
            Some(Embodiment {
                legacy: LEGACY.contains(&id.as_str()),
                aliases: p
                    .get("aliases")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                    .unwrap_or_default(),
                sensory: p.get("sensory").and_then(Value::as_u64).unwrap_or(0),
                output: p.get("output").and_then(Value::as_u64).unwrap_or(0),
                record,
                id,
                engines,
            })
        })
        .collect();
    out.sort_by(|a, b| b.legacy.cmp(&a.legacy).then(a.id.cmp(&b.id)));
    out
}

/// How a network with `inputs` and `outputs` compares with `body` by
/// channel counts only (a badge for lists).
pub fn io_fit(inputs: u64, outputs: u64, body: &Embodiment) -> IoFit {
    let direct = inputs == body.sensory && outputs == body.output;
    let side = |what: &str, net: u64, body: u64| -> Option<String> {
        match net.cmp(&body) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Less => Some(format!(
                "{} of the body's {body} {what} have no network channel",
                body - net
            )),
            std::cmp::Ordering::Greater => Some(format!(
                "{} network {what} channels have no body counterpart",
                net - body
            )),
        }
    };
    let notes: Vec<String> = [
        side("sensor", inputs, body.sensory),
        side("motor", outputs, body.output),
    ]
    .into_iter()
    .flatten()
    .collect();
    IoFit {
        network_inputs: inputs,
        network_outputs: outputs,
        body_sensors: body.sensory,
        body_motors: body.output,
        direct,
        note: if direct {
            "equal channel counts; names are checked by the binding check".into()
        } else {
            format!("needs a sensory/motor projection: {}", notes.join("; "))
        },
    }
}

/// The network side of a binding from a node table.
pub fn network_io(name: &str, table: &NodeTable) -> NetworkIo {
    let labels = |pop: Population| -> Vec<Option<String>> {
        table
            .range(pop)
            .map(|r| table.nodes[r].iter().map(|n| n.label.clone()).collect())
            .unwrap_or_default()
    };
    let m = &table.meta;
    NetworkIo {
        name: name.into(),
        sensory: labels(Population::Sensory),
        outputs: labels(Population::Output),
        dt_ms: (m.step > 0 && m.t_ms > 0.0).then(|| m.t_ms / m.step as f64),
        pinned_io_digest: m.pinned_io_digest.clone(),
    }
}

/// Provenance of a body sensor on an engine. Simulators measure every
/// channel of the record. The stock Freenove FNK0052 kit measures
/// acceleration and rotation (MPU6050), camera (OV5647) and range
/// (HC-SR04); joint angles can only be estimated from the commanded servo
/// positions (efference copy: the MG996R has no position feedback), and
/// it has no foot contact sensors. Owner decision D3 (17 Dec, final):
/// estimated channels are efference copies, labelled as such, and foot
/// contacts stay unavailable until foot switches are added.
fn sensor_source(engine: Engine, kind: &str) -> (ChannelSource, &'static str) {
    if engine != Engine::FreenoveHexapod {
        return (ChannelSource::Real, "measured by the engine");
    }
    let k = kind.to_ascii_lowercase();
    if k.contains("angle") || k.contains("angular") {
        (
            ChannelSource::Estimated,
            "estimated: efference copy of the commanded servo position (no joint encoder; D3)",
        )
    } else if k.contains("contact") || k.contains("foot") || k.contains("touch") {
        (
            ChannelSource::Unavailable,
            "unavailable until foot switches are added (D3)",
        )
    } else if k.contains("accel") || k.contains("gyro") {
        (ChannelSource::Real, "MPU6050")
    } else if k.contains("camera") || k.contains("retina") {
        (ChannelSource::Real, "OV5647 camera")
    } else if k.contains("range") || k.contains("sonar") || k.contains("ultrasonic") {
        (ChannelSource::Real, "HC-SR04 ultrasonic")
    } else if k.contains("energy") {
        (ChannelSource::Estimated, "battery-voltage proxy")
    } else {
        (
            ChannelSource::Unavailable,
            "no real source for this channel",
        )
    }
}

/// Bind channels by label: every body channel once, every network channel
/// once. Unlabelled networks bind by position (flagged as unverified).
fn bind(
    body: &[(String, String)],
    network: &[Option<String>],
    source: &dyn Fn(&str) -> (ChannelSource, &'static str),
) -> (Vec<ChannelBinding>, Coverage) {
    let labelled = network.iter().any(Option::is_some);
    let mut out = Vec::with_capacity(body.len().max(network.len()));
    let mut used = HashSet::new();
    let index: HashMap<&str, usize> = body
        .iter()
        .enumerate()
        .map(|(i, (n, _))| (n.as_str(), i))
        .collect();
    let mut bound_body = vec![None; body.len()];
    if labelled {
        for (j, l) in network.iter().enumerate() {
            if let Some(i) = l.as_deref().and_then(|l| index.get(l).copied())
                && used.insert(i)
            {
                bound_body[i] = Some(j);
            }
        }
    } else if network.len() == body.len() {
        for (i, b) in bound_body.iter_mut().enumerate() {
            *b = Some(i);
        }
    }
    let mut net_bound = vec![false; network.len()];
    for (i, (name, kind)) in body.iter().enumerate() {
        let (src, note) = source(kind);
        match bound_body[i] {
            Some(j) => {
                net_bound[j] = true;
                out.push(ChannelBinding {
                    body: Some(name.clone()),
                    network: Some(network[j].clone().unwrap_or_else(|| format!("#{j}"))),
                    kind: kind.clone(),
                    matched: if labelled {
                        ChannelMatch::Label
                    } else {
                        ChannelMatch::Position
                    },
                    source: src,
                    note: if labelled {
                        note.to_string()
                    } else {
                        format!("{note}; bound by position only (network cells unlabelled)")
                    },
                });
            }
            None => out.push(ChannelBinding {
                body: Some(name.clone()),
                network: None,
                kind: kind.clone(),
                matched: ChannelMatch::UnmatchedBody,
                source: src,
                note: "no network cell carries this name".into(),
            }),
        }
    }
    for (j, l) in network.iter().enumerate() {
        if !net_bound[j] {
            out.push(ChannelBinding {
                body: None,
                network: Some(l.clone().unwrap_or_else(|| format!("#{j}"))),
                kind: String::new(),
                matched: ChannelMatch::UnmatchedNetwork,
                source: ChannelSource::Unavailable,
                note: "no body channel has this name".into(),
            });
        }
    }
    let mut c = Coverage {
        body_channels: body.len(),
        network_channels: network.len(),
        ..Default::default()
    };
    for b in &out {
        match b.matched {
            ChannelMatch::Label => c.matched += 1,
            ChannelMatch::Position => c.positional += 1,
            ChannelMatch::UnmatchedBody => c.unmatched_body += 1,
            ChannelMatch::UnmatchedNetwork => c.unmatched_network += 1,
        }
        if matches!(b.matched, ChannelMatch::Label | ChannelMatch::Position) {
            match b.source {
                ChannelSource::Real => c.real += 1,
                ChannelSource::Estimated => c.estimated += 1,
                ChannelSource::Unavailable => c.unavailable += 1,
            }
        }
    }
    (out, c)
}

/// Check `net` against `body` on `engine` from the body record under
/// `dir`. Reads only local files; call it off the UI thread (records are
/// a few hundred kilobytes).
pub fn binding_check(
    dir: &Path,
    body: &Embodiment,
    engine: Engine,
    net: &NetworkIo,
) -> Result<BindingCheck, String> {
    let rel = body
        .record
        .as_deref()
        .ok_or_else(|| format!("{} has no body record", body.id))?;
    let raw = std::fs::read_to_string(dir.join(rel)).map_err(|e| format!("{rel}: {e}"))?;
    let rec: Value = serde_json::from_str(&raw).map_err(|e| format!("{rel}: {e}"))?;
    let io = rec
        .get("io")
        .ok_or_else(|| format!("{rel}: no io section"))?;
    let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    // Networks bind by the body's neural names (what the bridges and the
    // SONATA body binding write); the sensor and output names otherwise.
    let neural = |k: &str| -> Vec<String> {
        io.get(k)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let neural_sensory = neural("neural_sensory_names");
    let neural_output = neural("neural_output_names");
    let sensors: Vec<(String, String)> = io
        .get("sensors")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .enumerate()
                .map(|(i, s)| {
                    let name = neural_sensory
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| str_of(s, "name"));
                    (name, str_of(s, "kind"))
                })
                .collect()
        })
        .unwrap_or_default();
    let motors: Vec<(String, String)> = io
        .get("output_names")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .enumerate()
                .map(|(i, n)| {
                    let name = neural_output
                        .get(i)
                        .cloned()
                        .unwrap_or_else(|| n.to_string());
                    (name, "motor".to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    let (s_bind, s_cov) = bind(&sensors, &net.sensory, &|k| sensor_source(engine, k));
    let motor_source = |_: &str| -> (ChannelSource, &'static str) {
        if engine == Engine::FreenoveHexapod {
            (ChannelSource::Real, "servo command (PCA9685)")
        } else {
            (ChannelSource::Real, "engine actuator")
        }
    };
    let (m_bind, m_cov) = bind(&motors, &net.outputs, &motor_source);
    let body_dt_us = io.get("dt_us").and_then(Value::as_u64).unwrap_or(0);
    let mut problems = Vec::new();
    let (clock_ok, clock_note) = if body_dt_us != FRAME_US {
        (
            false,
            format!("body frame {body_dt_us} µs; the AER contract is {FRAME_US} µs"),
        )
    } else {
        match net.dt_ms {
            None => (true, "2 ms frames; network step unknown".into()),
            Some(dt) if dt > 0.0 => {
                let per = 2.0 / dt;
                if (per - per.round()).abs() < 1e-6 && per.round() >= 1.0 {
                    (
                        true,
                        format!(
                            "2 ms frames; network step {dt} ms ({} step(s) per frame)",
                            per.round()
                        ),
                    )
                } else {
                    (
                        false,
                        format!("2 ms frames do not divide into the network step of {dt} ms"),
                    )
                }
            }
            Some(dt) => (false, format!("network step {dt} ms")),
        }
    };
    if !clock_ok {
        problems.push(format!("clock: {clock_note}"));
    }
    let io_digest = str_of(io, "digest");
    let model_digest = str_of(&rec, "digest");
    let (digest_ok, digest_note) = match &net.pinned_io_digest {
        None => (
            None,
            "network not pinned to a body (untrained for it)".to_string(),
        ),
        Some(d) if *d == io_digest => {
            (Some(true), "network pinned to this body's IO digest".into())
        }
        Some(_) => (
            Some(false),
            "network was trained for a different IO digest of this body".into(),
        ),
    };
    if digest_ok == Some(false) {
        problems.push(format!("digest: {digest_note}"));
    }
    let controller_transfer = rec
        .get("controller_transfer")
        .and_then(Value::as_str)
        .map(str::to_string);
    let transfer_blocked = controller_transfer
        .as_deref()
        .is_some_and(|s| s.starts_with("blocked"));
    if transfer_blocked {
        problems.push("controller transfer is blocked until calibrated".into());
    }
    if s_cov.unmatched_network > 0 || m_cov.unmatched_network > 0 {
        problems.push(format!(
            "{} sensory and {} output network cells match no body channel",
            s_cov.unmatched_network, m_cov.unmatched_network
        ));
    }
    if s_cov.positional + m_cov.positional > 0 {
        problems.push("network cells are unlabelled: bound by position only, unverified".into());
    }
    let engine_opt = body.engines.iter().find(|e| e.engine == engine);
    let bindable = problems.is_empty() && s_cov.matched + m_cov.matched > 0;
    let mut summary = format!(
        "{} of {} sensors and {} of {} motors label-matched",
        s_cov.matched, s_cov.body_channels, m_cov.matched, m_cov.body_channels
    );
    let missing = s_cov.estimated + s_cov.unavailable;
    if missing > 0 {
        summary.push_str(&format!(
            "; {} bound sensors are estimated ({}) or unavailable ({}) on {}",
            missing,
            s_cov.estimated,
            s_cov.unavailable,
            engine.title()
        ));
    }
    if s_cov.unmatched_body + m_cov.unmatched_body > 0 {
        summary.push_str(&format!(
            "; {} body sensors and {} motors unbound",
            s_cov.unmatched_body, m_cov.unmatched_body
        ));
    }
    Ok(BindingCheck {
        network: net.name.clone(),
        body: body.id.clone(),
        engine,
        sensors: s_bind,
        motors: m_bind,
        sensor_coverage: s_cov,
        motor_coverage: m_cov,
        body_dt_us,
        network_dt_ms: net.dt_ms,
        clock_ok,
        clock_note,
        model_digest,
        io_digest,
        digest_ok,
        digest_note,
        controller_transfer,
        transfer_blocked,
        acceptance: engine_opt.and_then(|e| e.acceptance.clone()),
        portability: PORTABILITY_NOTE.into(),
        summary,
        bindable,
        problems,
        cell_binding: None,
    })
}
