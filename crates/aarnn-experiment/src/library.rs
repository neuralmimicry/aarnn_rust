// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The model library: network templates, body profiles and worlds,
//! stimulus protocols and the example gallery. All of it is read-only data
//! that tools and chat may show to a model.

use crate::spec::{EmbodimentEngine, ExperimentSpec, TopologyClass};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;

/// A network template the executor can build.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Template {
    pub id: String,
    pub title: String,
    pub description: String,
    /// Biomimicry profile.
    pub species: String,
    /// Default morphological topology of its neurons.
    pub topology: TopologyClass,
    /// Body profile whose sensors and motors it matches, if any.
    pub body: Option<String>,
    /// Accepted `variant` values (for example Izhikevich presets).
    pub variants: Vec<String>,
}

/// A body profile from the embodiment registry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Body {
    pub id: String,
    pub aliases: Vec<String>,
    pub sensory: u32,
    pub output: u32,
    /// A trained network ships for this body.
    pub trained_network: bool,
    pub engines: Vec<EmbodimentEngine>,
    /// Worlds known to exist for it (generic worlds are always allowed).
    pub worlds: Vec<String>,
}

/// Worlds every simulated body may use.
pub const GENERIC_WORLDS: &[&str] = &[
    "flat_ground",
    "food_patch_arena",
    "obstacle_course",
    "uneven_terrain",
];

const LEGACY_WEBOTS_WORLDS: &[(&str, &str)] = &[
    ("celegans", "celegans_neuroworld"),
    ("drosophila_banc", "drosophila_neuroworld"),
    ("drosophila_fafb", "drosophila_neuroworld"),
    ("hexapod", "hexapod_neuroworld"),
    ("nao", "nao_neuroworld"),
    ("zebrafish", "zebrafish_neuroworld"),
];

const REGISTRY: &str =
    include_str!("../../../sim/content/embodiments/generated/registry.generated.json");

#[derive(Deserialize)]
struct RegistryFile {
    profiles: Vec<RegistryProfile>,
}

#[derive(Deserialize)]
struct RegistryProfile {
    id: String,
    aliases: Vec<String>,
    sensory: u32,
    output: u32,
    #[serde(default)]
    network: String,
}

/// Every body profile.
pub fn bodies() -> &'static [Body] {
    static BODIES: OnceLock<Vec<Body>> = OnceLock::new();
    BODIES.get_or_init(|| {
        let registry: RegistryFile = serde_json::from_str(REGISTRY).unwrap_or(RegistryFile {
            profiles: Vec::new(),
        });
        registry
            .profiles
            .into_iter()
            .map(|profile| {
                let mut engines = vec![
                    EmbodimentEngine::Mujoco,
                    EmbodimentEngine::Webots,
                    EmbodimentEngine::Isaac,
                    EmbodimentEngine::Unity,
                    EmbodimentEngine::Unreal,
                ];
                if profile.id == "hexapod" {
                    engines.push(EmbodimentEngine::RealHexapod);
                }
                let mut worlds = vec![profile.id.clone()];
                worlds.extend(
                    LEGACY_WEBOTS_WORLDS
                        .iter()
                        .filter(|(body, _)| *body == profile.id)
                        .map(|(_, world)| world.to_string()),
                );
                match profile.id.as_str() {
                    "celegans" => worlds.push("chemotaxis_plate".into()),
                    "hexapod" => worlds.push("lab_floor".into()),
                    "nao" => worlds.push("living_room".into()),
                    _ => {}
                }
                Body {
                    trained_network: !profile.network.is_empty(),
                    id: profile.id,
                    aliases: profile.aliases,
                    sensory: profile.sensory,
                    output: profile.output,
                    engines,
                    worlds,
                }
            })
            .collect()
    })
}

/// A body by id or alias.
pub fn body(name: &str) -> Option<&'static Body> {
    let key = name
        .trim()
        .to_ascii_lowercase()
        .replace([' ', '-', '.'], "_");
    bodies()
        .iter()
        .find(|b| b.id == key || b.aliases.contains(&key))
}

pub fn world_known(world: &str, body: &Body) -> bool {
    GENERIC_WORLDS.contains(&world) || body.worlds.iter().any(|w| w == world)
}

/// Network templates.
pub fn templates() -> Vec<Template> {
    let presets: Vec<String> = ["RS", "IB", "CH", "FS", "LTS", "RZ", "TC"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    vec![
        Template {
            id: "single_cell".into(),
            title: "Single neuron".into(),
            description: "One membrane neuron with an afferent and an efferent partner, for current-clamp protocols (IV, F-I, rheobase). Variants are Izhikevich firing classes; RS stands in for a regular-spiking pyramidal cell.".into(),
            species: "human".into(),
            topology: TopologyClass::Multipolar,
            body: None,
            variants: presets,
        },
        Template {
            id: "cortical_column".into(),
            title: "Small cortical circuit".into(),
            description: "A layered excitatory and inhibitory circuit with human biomimicry defaults, growth, plasticity and neuromodulated transmission.".into(),
            species: "human".into(),
            topology: TopologyClass::Multipolar,
            body: None,
            variants: Vec::new(),
        },
        Template {
            id: "celegans".into(),
            title: "C. elegans nervous system".into(),
            description: "C. elegans biomimicry profile sized for the worm body (sensory and motor channels match the celegans body).".into(),
            species: "celegans".into(),
            topology: TopologyClass::Unipolar,
            body: Some("celegans".into()),
            variants: Vec::new(),
        },
        Template {
            id: "drosophila".into(),
            title: "Drosophila brain and nerve cord".into(),
            description: "Drosophila biomimicry profile (unipolar neurons, spike initiation on the neurite) sized for the BANC fly body.".into(),
            species: "drosophila".into(),
            topology: TopologyClass::Unipolar,
            body: Some("drosophila_banc".into()),
            variants: Vec::new(),
        },
        Template {
            id: "hexapod".into(),
            title: "Hexapod locomotor network".into(),
            description: "Hexapod profile sized for the Freenove hexapod body (simulated or real).".into(),
            species: "hexapod".into(),
            topology: TopologyClass::Unipolar,
            body: Some("hexapod".into()),
            variants: Vec::new(),
        },
        Template {
            id: "zebrafish".into(),
            title: "Larval zebrafish".into(),
            description: "Zebrafish profile sized for the zebrafish body.".into(),
            species: "zebrafish".into(),
            topology: TopologyClass::Multipolar,
            body: Some("zebrafish".into()),
            variants: Vec::new(),
        },
        Template {
            id: "nao".into(),
            title: "Humanoid (NAO V6) brain".into(),
            description: "Human profile sized for a private NAO V6 body. This is never the shared brain.".into(),
            species: "human".into(),
            topology: TopologyClass::Multipolar,
            body: Some("nao".into()),
            variants: Vec::new(),
        },
    ]
}

pub fn template(id: &str) -> Option<Template> {
    templates().into_iter().find(|t| t.id == id)
}

/// Stimulus protocols, named after the electrophysiology protocols they
/// reproduce. Each gives a stimulus block to paste into `stimuli`.
pub fn protocols() -> Value {
    json!([
        {"id": "IV", "title": "Current-voltage steps",
         "description": "Hyperpolarising and small depolarising steps; read the steady-state voltage at each amplitude.",
         "stimulus": {"type": "constant_current", "amplitude_na": [-0.1964, -0.1178, -0.0393, 0.0393],
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 3000}},
         "analysis": {"type": "scan_curve", "measure": "steady_state_voltage"}},
        {"id": "IDRest", "title": "Firing at rest",
         "description": "Long steps relative to rheobase; read the F-I relation and adaptation.",
         "stimulus": {"type": "relative_constant_current", "percentage_of_rheobase": [150, 200, 250],
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 2000}},
         "analysis": {"type": "scan_curve", "measure": "mean_rate"}},
        {"id": "IDThreshold", "title": "Threshold search",
         "description": "Short steps around rheobase to find the firing threshold.",
         "stimulus": {"type": "relative_constant_current", "percentage_of_rheobase": [50, 70, 90, 110, 130],
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 270}}},
        {"id": "APWaveform", "title": "Action potential shape",
         "description": "Brief strong steps to evoke a few spikes for waveform analysis.",
         "stimulus": {"type": "relative_constant_current", "percentage_of_rheobase": [250, 275],
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 50}}},
        {"id": "Ramp", "title": "Current ramp",
         "description": "Slowly rising current; the first spike gives the dynamic threshold.",
         "stimulus": {"type": "relative_linear_current", "start_percentage_of_rheobase": 0,
                      "end_percentage_of_rheobase": 500,
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 3000}}},
        {"id": "SineSpec", "title": "Sinusoidal drive",
         "description": "Sinusoidal current at several frequencies (impedance profile).",
         "stimulus": {"type": "sinusoidal_current", "amplitude_na": 0.05, "frequency_hz": [1, 5, 10, 20, 40],
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 5000}}},
        {"id": "Noise", "title": "Fluctuating current",
         "description": "Ornstein-Uhlenbeck noise around a mean relative to rheobase (in-vivo-like drive).",
         "stimulus": {"type": "relative_noise_current", "mean_percentage_of_rheobase": 80,
                      "sd_percentage_of_rheobase": 30, "tau_ms": 5,
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 5000}}},
        {"id": "PoissonDrive", "title": "Poisson afferent drive",
         "description": "Independent Poisson trains into afferents or any set.",
         "stimulus": {"type": "poisson_spikes", "rate_hz": [10, 50, 150],
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 1000}}},
        {"id": "SynchronousVolley", "title": "Synchronous volley",
         "description": "One spike in every targeted neuron at each timestamp (paired-pulse when repeated).",
         "stimulus": {"type": "synchronous_spikes",
                      "delivery": {"targeted": "<set>", "timestamps": "<t>", "duration_ms": 1}}},
        {"id": "NeuromodulatorPulse", "title": "Neuromodulator pulse",
         "description": "Raise dopamine, acetylcholine, serotonin or noradrenaline for a period.",
         "stimulus": {"type": "neuromodulator_pulse", "modulator": "dopamine", "level": [0.2, 0.8],
                      "timestamps": "<t>", "duration_ms": 500}}
    ])
}

/// A gallery entry: the plain-English request and the spec it maps to.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct Example {
    pub id: String,
    pub request: String,
    pub notes: String,
    pub spec: ExperimentSpec,
}

fn example(id: &str, request: &str, notes: &str, spec: Value) -> Example {
    Example {
        id: id.into(),
        request: request.into(),
        notes: notes.into(),
        spec: serde_json::from_value(spec).unwrap_or_else(|error| panic!("example {id}: {error}")),
    }
}

/// The example gallery.
pub fn examples() -> Vec<Example> {
    vec![
        example(
            "fly_sugar_mn9",
            "Drive the fly's sugar neurons at 50 and 150 Hz and see if MN9 fires",
            "Needs a fly network with cell-type and modality labels (a connectome import, or the drosophila template once labelled). Two runs, one per rate. Compare MN9's rate in the stimulus window with the baseline.",
            json!({
                "info": {"title": "Sugar drive to MN9", "hypothesis": "Sugar gustatory input recruits the proboscis motor neuron MN9 in a rate-dependent way.", "tags": ["drosophila", "feeding"]},
                "initialise": {"network": {"kind": "template", "template": "drosophila"}, "duration_ms": 1500, "random_seed": 1},
                "neuron_sets": {
                    "sugar": {"type": "property", "property": "modality", "values": ["sugar"]},
                    "mn9": {"type": "property", "property": "cell_type", "values": ["MN9"]}
                },
                "timestamps": {"onset": {"type": "single", "start_time_ms": 300}},
                "stimuli": {"sugar_drive": {"type": "poisson_spikes", "rate_hz": [50, 150],
                    "delivery": {"targeted": "sugar", "timestamps": "onset", "duration_ms": 1000}}},
                "recordings": {
                    "mn9_spikes": {"type": "spikes", "neuron_set": "mn9"},
                    "sugar_spikes": {"type": "spikes", "neuron_set": "sugar"}
                },
                "analyses": {
                    "mn9_rates": {"type": "firing_rates", "recording": "mn9_spikes"},
                    "mn9_response": {"type": "response_comparison", "recording": "mn9_spikes",
                        "baseline": {"start_ms": 0, "end_ms": 300}, "response": {"start_ms": 300, "end_ms": 1300}}
                }
            }),
        ),
        example(
            "l5_iv_curve",
            "IV curve of a L5 pyramidal cell",
            "Uses the single-cell template with the regular-spiking class standing in for a thick-tufted L5 pyramidal cell; use an imported SONATA L5 cell for morphology-specific results. Four runs, one per amplitude.",
            json!({
                "info": {"title": "L5 pyramidal IV curve", "tags": ["single-cell", "iv"]},
                "initialise": {"network": {"kind": "template", "template": "single_cell", "variant": "RS"}, "duration_ms": 4000, "v_init_mv": -70},
                "neuron_sets": {"cell": {"type": "population", "population": "hidden"}},
                "timestamps": {"step_on": {"type": "single", "start_time_ms": 500}},
                "stimuli": {"iv_steps": {"type": "constant_current", "amplitude_na": [-0.1964, -0.1178, -0.0393, 0.0393],
                    "delivery": {"targeted": "cell", "timestamps": "step_on", "duration_ms": 3000}}},
                "recordings": {"soma_v": {"type": "voltage", "neuron_set": "cell", "dt_ms": 0.5}},
                "analyses": {"iv": {"type": "scan_curve", "recording": "soma_v", "measure": "steady_state_voltage",
                    "window": {"start_ms": 2500, "end_ms": 3500}}}
            }),
        ),
        example(
            "celegans_grow_chemotaxis",
            "Grow a C. elegans network for 10 minutes then test chemotaxis in MuJoCo",
            "Ten simulated minutes of development (growth and pruning on), then a one-minute closed-loop MuJoCo episode on a chemotaxis plate. Runs once an embodiment executor is connected; until then it validates and estimates.",
            json!({
                "info": {"title": "C. elegans development then chemotaxis", "tags": ["celegans", "embodied", "growth"]},
                "initialise": {"network": {"kind": "template", "template": "celegans"}, "duration_ms": 60000, "development_ms": 600000, "random_seed": [1, 2, 3]},
                "neuron_sets": {"motor": {"type": "population", "population": "output"}},
                "recordings": {
                    "motor_spikes": {"type": "spikes", "neuron_set": "motor"},
                    "modulators": {"type": "neuromodulators", "dt_ms": 10}
                },
                "embodiment": {"engine": "mujoco", "body": "celegans", "world": "chemotaxis_plate",
                    "metrics": ["chemotaxis_index", "distance_travelled", "food_found"]},
                "analyses": {"motor_rates": {"type": "firing_rates", "recording": "motor_spikes"},
                    "modulation": {"type": "neuromodulator_summary", "recording": "modulators"}}
            }),
        ),
        example(
            "fly_vnc_walking",
            "Put the MaleCNS VNC in the MuJoCo fly and measure walking",
            "Import the MaleCNS ventral nerve cord first (import-network skill); set `import_id` to the result. The body's motor channels must match the import's motor neurons.",
            json!({
                "info": {"title": "MaleCNS VNC walking in MuJoCo", "tags": ["drosophila", "embodied", "locomotion"]},
                "initialise": {"network": {"kind": "imported", "import_id": "<malecns-vnc import id>"}, "duration_ms": 10000},
                "neuron_sets": {"motor": {"type": "population", "population": "output"}},
                "recordings": {"motor_spikes": {"type": "spikes", "neuron_set": "motor"}},
                "embodiment": {"engine": "mujoco", "body": "drosophila_banc", "world": "flat_ground",
                    "metrics": ["distance_travelled", "mean_speed", "gait_regularity", "falls"]},
                "analyses": {"motor_rates": {"type": "firing_rates", "recording": "motor_spikes"}}
            }),
        ),
        example(
            "hexapod_real_stand",
            "Run the hexapod CPG on the real robot in stand mode",
            "Physical robot: risk class R5. A person must approve this session, and the robot bridge's arm/disarm and emergency stop apply. Stand mode keeps the robot in its supported stand.",
            json!({
                "info": {"title": "Hexapod CPG on the real robot (stand)", "tags": ["hexapod", "real-robot", "cpg"]},
                "initialise": {"network": {"kind": "template", "template": "hexapod"}, "duration_ms": 60000},
                "neuron_sets": {"motor": {"type": "population", "population": "output"}},
                "recordings": {"motor_spikes": {"type": "spikes", "neuron_set": "motor"},
                    "telemetry": {"type": "robot_telemetry", "dt_ms": 20}},
                "embodiment": {"engine": "real_hexapod", "body": "hexapod", "world": "lab_floor", "mode": "stand",
                    "metrics": ["gait_regularity", "falls"]},
                "analyses": {"motor_rates": {"type": "firing_rates", "recording": "motor_spikes"}}
            }),
        ),
        example(
            "nao_getup_any_angle",
            "Can my NAO get up from lying on its back, side and front in Webots?",
            "Coupled scan over start roll; one run per pose. Uses a private NAO body, never the shared brain's robot.",
            json!({
                "info": {"title": "NAO get-up from any angle", "tags": ["nao", "embodied", "get-up"]},
                "initialise": {"network": {"kind": "template", "template": "nao"}, "duration_ms": 30000},
                "neuron_sets": {"motor": {"type": "population", "population": "output"}},
                "recordings": {"motor_spikes": {"type": "spikes", "neuron_set": "motor"}},
                "embodiment": {"engine": "webots", "body": "nao", "world": "nao_neuroworld",
                    "start_pose": {"roll_deg": [180, 90, 0]},
                    "metrics": ["get_up_success", "falls"]},
                "analyses": {"motor_rates": {"type": "firing_rates", "recording": "motor_spikes"}}
            }),
        ),
        example(
            "fi_curve_rheobase",
            "Plot the F-I curve of a fast-spiking interneuron from rheobase to three times rheobase",
            "Relative currents adapt to the cell's own rheobase.",
            json!({
                "info": {"title": "FS interneuron F-I curve", "tags": ["single-cell", "fi"]},
                "initialise": {"network": {"kind": "template", "template": "single_cell", "variant": "FS"}, "duration_ms": 1500},
                "neuron_sets": {"cell": {"type": "population", "population": "hidden"}},
                "timestamps": {"on": {"type": "single", "start_time_ms": 250}},
                "stimuli": {"steps": {"type": "relative_constant_current", "percentage_of_rheobase": [100, 150, 200, 250, 300],
                    "delivery": {"targeted": "cell", "timestamps": "on", "duration_ms": 1000}}},
                "recordings": {"cell_spikes": {"type": "spikes", "neuron_set": "cell"}},
                "analyses": {"fi": {"type": "scan_curve", "recording": "cell_spikes", "measure": "mean_rate",
                    "window": {"start_ms": 250, "end_ms": 1250}}}
            }),
        ),
    ]
}

/// The whole library as one JSON document (an MCP resource).
pub fn catalogue() -> Value {
    json!({
        "templates": templates(),
        "bodies": bodies(),
        "generic_worlds": GENERIC_WORLDS,
        "protocols": protocols(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validate::{ValidationPolicy, validate_spec};

    #[test]
    fn registry_loads_and_aliases_resolve() {
        assert!(bodies().len() >= 6);
        assert_eq!(body("fly").map(|b| b.id.as_str()), Some("drosophila_banc"));
        assert_eq!(body("Freenove").map(|b| b.id.as_str()), Some("hexapod"));
        assert!(
            body("hexapod")
                .unwrap()
                .engines
                .contains(&EmbodimentEngine::RealHexapod)
        );
        assert!(
            !body("nao")
                .unwrap()
                .engines
                .contains(&EmbodimentEngine::RealHexapod)
        );
    }

    #[test]
    fn every_example_passes_spec_validation() {
        for example in examples() {
            let report = validate_spec(&example.spec, &ValidationPolicy::default());
            let errors: Vec<_> = report.errors().collect();
            assert!(errors.is_empty(), "{}: {errors:#?}", example.id);
        }
    }
}
