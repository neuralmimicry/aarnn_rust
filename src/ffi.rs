// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! # Foreign Function Interface (FFI) Bridge
//!
//! This module provides a C-compatible API for integrating the neuromorphic
//! simulation engine into external applications written in C, C++, or Python.
//!
//! It is specifically designed for ultra-low-latency, in-process communication,
//! making it suitable for high-frequency robot control loops (e.g., within a
//! Webots controller).
//!
//! ## Workflow
//! 1. `nm_init()`: Initialize the engine with a JSON config.
//! 2. `nm_set_port_by_index()`: Copy sensor data from a C-style array into the engine.
//! 3. `nm_step()`: Advance the neural network simulation by one time step.
//! 4. `nm_get_port_by_index()`: Copy processed actuator values from the engine back to a C-style array.
//! 5. `nm_shutdown()`: Clean up resources.

#![cfg(feature = "ffi_bridge")]

use std::ffi::CStr;
use std::os::raw::{c_char, c_int};
use std::sync::{Mutex, OnceLock};

use crate::bridge::{
    ExternalRunnerBridge, InMemoryAdapter, IoMapping, PortKind, PortSpec, Quantizer,
};
use crate::config::{LIFParams, NetworkConfig, STDPParams};
#[cfg(feature = "ui")]
use crate::runner::Runner;

struct State {
    map: IoMapping,
    #[cfg(feature = "ui")]
    bridge: ExternalRunnerBridge<InMemoryAdapter, InMemoryAdapter>,
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();

fn parse_config(json: &str) -> anyhow::Result<(IoMapping, Runner, Quantizer)> {
    if let Ok(snapshot) = crate::runner::decode_snapshot_with_profile_backfill(json) {
        let net = snapshot.net.clone();
        let mut map = IoMapping::new(net.num_sensory_neurons, net.num_output_neurons);
        map.add_port(PortSpec::new(
            "__S_ALL__",
            PortKind::Sensor,
            0,
            net.num_sensory_neurons,
        ));
        map.add_port(PortSpec::new(
            "__O_ALL__",
            PortKind::Actuator,
            0,
            net.num_output_neurons,
        ));
        let lif = LIFParams::default();
        let stdp = STDPParams::default();
        let mut runner = Runner::new(
            lif,
            stdp,
            net.clone(),
            crate::sim::NeuronModel::Lif,
            crate::sim::Learning::Stdp,
        );
        let _ = runner.import_network_json(json);
        let quant = Quantizer {
            threshold: net.spike_io.threshold,
            probabilistic: true,
            spike_io: Some(net.spike_io),
        };
        return Ok((map, runner, quant));
    }

    // Schema:
    // - Minimal FFI: {"sensory":S, "output":O, "threshold":optional_f32, "s_names":[], "o_names":[]}
    // - Full config: a top-level NetworkConfig JSON with optional `spike_io`
    #[derive(serde::Deserialize)]
    #[serde(default)]
    struct Cfg {
        #[serde(flatten)]
        net: NetworkConfig,
        sensory: Option<usize>,
        output: Option<usize>,
        #[allow(dead_code)]
        threshold: Option<f32>,
        s_names: Option<Vec<String>>,
        o_names: Option<Vec<String>>,
    }

    impl Default for Cfg {
        fn default() -> Self {
            let net = NetworkConfig {
                num_hidden_layers: 2,
                num_hidden_per_layer_initial: 32,
                ..NetworkConfig::default()
            };
            Self {
                net,
                sensory: None,
                output: None,
                threshold: None,
                s_names: None,
                o_names: None,
            }
        }
    }

    let raw: serde_json::Value = serde_json::from_str(json)?;
    let has_spike_io = raw.get("spike_io").is_some()
        || raw.get("net").and_then(|net| net.get("spike_io")).is_some();
    let present: std::collections::HashSet<String> = raw
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    let mut cfg: Cfg = serde_json::from_value(raw)?;
    if let Some(migration) =
        crate::aarnn::nmda_retune::migrate_legacy_nmda_tuning(&mut cfg.net, &present)
    {
        migration.log_once();
    }
    if let Some(sensory) = cfg.sensory {
        cfg.net.num_sensory_neurons = sensory;
    }
    if let Some(output) = cfg.output {
        cfg.net.num_output_neurons = output;
    }
    if let Some(threshold) = cfg.threshold {
        cfg.net.spike_io.threshold = threshold;
    }
    let mut map = IoMapping::new(cfg.net.num_sensory_neurons, cfg.net.num_output_neurons);

    if let Some(names) = cfg.s_names {
        for (i, name) in names.iter().enumerate() {
            map.add_port(PortSpec::new(name, PortKind::Sensor, i, 1));
        }
    } else {
        map.add_port(PortSpec::new(
            "__S_ALL__",
            PortKind::Sensor,
            0,
            cfg.net.num_sensory_neurons,
        ));
    }

    if let Some(names) = cfg.o_names {
        for (i, name) in names.iter().enumerate() {
            map.add_port(PortSpec::new(name, PortKind::Actuator, i, 1));
        }
    } else {
        map.add_port(PortSpec::new(
            "__O_ALL__",
            PortKind::Actuator,
            0,
            cfg.net.num_output_neurons,
        ));
    }

    // Build a small fixed Runner unless a full config overrides those defaults.
    let lif = LIFParams::default();
    let stdp = STDPParams::default();
    let runner = Runner::new(
        lif,
        stdp,
        cfg.net.clone(),
        crate::sim::NeuronModel::Lif,
        crate::sim::Learning::Stdp,
    );
    let quant = Quantizer {
        threshold: cfg.threshold.unwrap_or(Quantizer::default().threshold),
        probabilistic: true,
        spike_io: has_spike_io.then_some(cfg.net.spike_io.clone()),
    };
    Ok((map, runner, quant))
}

#[unsafe(no_mangle)]
/// # Safety
///
/// `config_json` must be null or point to a valid NUL-terminated UTF-8 C
/// string for the duration of this call.
pub unsafe extern "C" fn nm_init(config_json: *const c_char) -> c_int {
    if config_json.is_null() {
        return -1;
    }
    let s = unsafe { CStr::from_ptr(config_json) };
    let json = match s.to_str() {
        Ok(x) => x,
        Err(_) => return -2,
    };
    let (map, runner, quant) = match parse_config(json) {
        Ok(t) => t,
        Err(_) => return -3,
    };
    let sensor = InMemoryAdapter::new(map.clone());
    let actuator = InMemoryAdapter::new(map.clone());
    let bridge = ExternalRunnerBridge::new(runner, map.clone(), sensor, actuator, quant);
    let state_instance = State {
        map: map.clone(),
        bridge,
    };
    if STATE.set(Mutex::new(state_instance)).is_err() {
        return -4;
    }
    #[cfg(feature = "opencl")]
    spawn_idle_device_release();
    0
}

/// The host simulator steps this runner; while it is paused nothing does,
/// so a device the GPU lease has taken back would stay held. Once a second,
/// when no step holds the state, drop a given-back device (host state is
/// authoritative between steps; the next step takes the current one).
#[cfg(feature = "opencl")]
fn spawn_idle_device_release() {
    let _ = std::thread::Builder::new()
        .name("nm-ffi-device-release".into())
        .spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(1));
                if let Some(Ok(mut state)) = STATE.get().map(Mutex::try_lock) {
                    state.bridge.runner.release_stale_device();
                }
            }
        });
}

#[unsafe(no_mangle)]
/// # Safety
///
/// `data` must be null or point to at least `len` readable `f32` values for
/// the duration of this call.
pub unsafe extern "C" fn nm_set_port_by_index(start: usize, len: usize, data: *const f32) -> c_int {
    let state_mutex = match STATE.get() {
        Some(m) => m,
        None => return -1,
    };
    let mut guard = state_mutex.lock().unwrap();
    if start.checked_add(len).unwrap_or(usize::MAX) > guard.map.total_sensor_values() {
        return -2;
    }
    if data.is_null() {
        return -3;
    }
    let src = unsafe { std::slice::from_raw_parts(data, len) };
    // Fast path: write directly into the bridge.sensor adapter internal buffer
    guard.bridge.sensor.set_inputs_at(start, src);
    0
}

#[unsafe(no_mangle)]
/// # Safety
///
/// `out` must be null or point to at least `len` writable `f32` values for
/// the duration of this call.
pub unsafe extern "C" fn nm_get_port_by_index(start: usize, len: usize, out: *mut f32) -> c_int {
    let state_mutex = match STATE.get() {
        Some(m) => m,
        None => return -1,
    };
    let guard = state_mutex.lock().unwrap();
    if start.checked_add(len).unwrap_or(usize::MAX) > guard.map.total_actuator_values() {
        return -2;
    }
    if out.is_null() {
        return -3;
    }
    let dst = unsafe { std::slice::from_raw_parts_mut(out, len) };
    // Read directly from the bridge's actuator adapter (latest outputs)
    guard.bridge.actuator.get_outputs_at(start, dst);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn nm_step(t_ms: f64) -> c_int {
    let state_mutex = match STATE.get() {
        Some(m) => m,
        None => return -1,
    };
    let mut guard = state_mutex.lock().unwrap();
    // Step using the already staged bridge.sensor internal buffer
    let _ = guard.bridge.step(t_ms);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn nm_set_quantizer_threshold(threshold: f32) -> c_int {
    let state_mutex = match STATE.get() {
        Some(m) => m,
        None => return -1,
    };
    let mut guard = state_mutex.lock().unwrap();
    guard.bridge.quant.threshold = threshold;
    if let Some(io_cfg) = guard.bridge.quant.spike_io.as_mut() {
        io_cfg.threshold = threshold;
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn nm_shutdown() {
    // Drop state by replacing with a fresh OnceLock (not supported); simply leak for process lifetime
}
