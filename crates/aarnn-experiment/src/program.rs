// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Compiles one expanded run into a deterministic per-step program, and
//! records what the engine does.
//!
//! The program is engine-neutral: an executor asks it for the inputs of
//! each step (membrane currents, forced spikes, afferent spikes, voltage
//! clamps, neuromodulator levels, weight changes) and feeds back what the
//! engine did through [`Probe`] and the step's spikes. Random processes use
//! [`crate::rng::Rng`] streams keyed by run seed, stimulus and neuron, so a
//! rerun is bit-identical.

use crate::artefacts::{NeuromodulatorTrace, RateSeries, RunArtefacts, SpikeData, TraceData};
use crate::network::NeuronAddress;
use crate::rng::Rng;
use crate::spec::*;
use crate::waveform::{At, Waveform, spike_probability};
use std::collections::{BTreeMap, HashMap};

/// Membrane capacitance used when the spec gives none (Izhikevich 2007,
/// regular-spiking neocortical pyramidal cell).
pub const DEFAULT_CAPACITANCE_PF: f64 = 100.0;
/// Potential silenced neurons are held at (near the K+ reversal, as with an
/// inhibitory opsin or Kir channel overexpression).
pub const SILENCE_MV: f64 = -90.0;

#[derive(Clone, Debug)]
struct CurrentSource {
    neurons: Vec<NeuronAddress>,
    /// nA per waveform unit, per neuron (rheobase for relative currents,
    /// a distribution sample or 1 for absolute ones).
    scales: Vec<f64>,
    waveform: Waveform,
    windows: Vec<(u64, u64)>,
    noise_state: Vec<f64>,
    rng: Rng,
}

#[derive(Clone, Debug)]
enum SpikePattern {
    Poisson {
        rate_hz: f64,
    },
    SinusoidalPoisson {
        min_hz: f64,
        max_hz: f64,
        frequency_hz: f64,
    },
    Regular {
        period_steps: u64,
    },
    Synchronous,
}

#[derive(Clone, Debug)]
struct SpikeSource {
    neurons: Vec<NeuronAddress>,
    pattern: SpikePattern,
    windows: Vec<(u64, u64)>,
    rng: Rng,
}

/// A weight change between two sets from a step on.
#[derive(Clone, Debug, PartialEq)]
pub struct WeightEvent {
    pub step: u64,
    pub source: Vec<NeuronAddress>,
    pub target: Vec<NeuronAddress>,
    pub factor: f64,
}

/// A receptor block on a set from a step on.
#[derive(Clone, Debug, PartialEq)]
pub struct ReceptorBlockEvent {
    pub step: u64,
    pub neurons: Vec<NeuronAddress>,
    pub receptor: Receptor,
    pub fraction: f64,
}

/// Inputs of one step. Buffers are reused between steps.
#[derive(Clone, Debug, Default)]
pub struct StepInputs {
    /// Injected current per neuron (nA), summed over sources.
    pub current_na: HashMap<NeuronAddress, f64>,
    /// Hidden and output neurons made to fire this step.
    pub forced_spikes: Vec<NeuronAddress>,
    /// Afferent (sensory) indices that spike this step.
    pub sensory_spikes: Vec<u32>,
    /// Neurons held at a potential this step (mV).
    pub clamp_mv: Vec<(NeuronAddress, f64)>,
    /// Levels to impose this step (dopamine, acetylcholine, serotonin,
    /// noradrenaline); `None` leaves the engine's own dynamics.
    pub neuromodulators: [Option<f64>; 4],
    /// Weight events due this step.
    pub weight_events: Vec<WeightEvent>,
    pub receptor_blocks: Vec<ReceptorBlockEvent>,
}

impl StepInputs {
    fn clear(&mut self) {
        self.current_na.clear();
        self.forced_spikes.clear();
        self.sensory_spikes.clear();
        self.clamp_mv.clear();
        self.neuromodulators = [None; 4];
        self.weight_events.clear();
        self.receptor_blocks.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.current_na.is_empty()
            && self.forced_spikes.is_empty()
            && self.sensory_spikes.is_empty()
            && self.clamp_mv.is_empty()
            && self.neuromodulators.iter().all(Option::is_none)
            && self.weight_events.is_empty()
            && self.receptor_blocks.is_empty()
    }
}

/// What a recorder reads from the engine.
pub trait Probe {
    fn voltage_mv(&self, neuron: NeuronAddress) -> f64;
    /// Receptor state of a neuron (engine units).
    fn synaptic(&self, neuron: NeuronAddress, receptor: Receptor) -> f64;
    /// Dopamine, acetylcholine, serotonin, noradrenaline.
    fn neuromodulators(&self) -> [f64; 4];
}

#[derive(Clone, Debug)]
enum RecordingPlan {
    Spikes {
        name: String,
        slots: HashMap<NeuronAddress, usize>,
        data: SpikeData,
    },
    Trace {
        name: String,
        every: u64,
        receptor: Option<Receptor>,
        data: TraceData,
    },
    Neuromodulators {
        name: String,
        every: u64,
        data: NeuromodulatorTrace,
    },
    Rate {
        name: String,
        bin_steps: u64,
        members: HashMap<NeuronAddress, ()>,
        count: u64,
        data: RateSeries,
    },
}

/// A compiled run.
#[derive(Clone, Debug)]
pub struct RunProgram {
    pub index: u32,
    pub dt_ms: f64,
    pub development_steps: u64,
    pub steps: u64,
    pub seed: u64,
    pub v_init_mv: Option<f64>,
    pub capacitance_pf: f64,
    pub initial_neuromodulators: [Option<f64>; 4],
    pub threshold_offsets: Vec<(NeuronAddress, f64)>,
    pub sets: BTreeMap<String, Vec<NeuronAddress>>,
    currents: Vec<CurrentSource>,
    spikes: Vec<SpikeSource>,
    replay: BTreeMap<u64, Vec<NeuronAddress>>,
    neuromod_windows: Vec<(usize, f64, u64, u64)>,
    silence: Vec<(Vec<NeuronAddress>, u64, u64)>,
    weight_events: Vec<WeightEvent>,
    receptor_blocks: Vec<ReceptorBlockEvent>,
    recordings: Vec<RecordingPlan>,
    /// Bytes recorded so far (4 per stored value).
    recorded_bytes: u64,
    /// Most bytes the run may record; recording stops at the limit.
    max_result_bytes: u64,
    result_budget_exceeded: bool,
}

pub fn timestamps_ms(timestamps: &Timestamps) -> Vec<f64> {
    match timestamps {
        Timestamps::Single(t) => vec![t.start_time_ms.get()],
        Timestamps::Regular(t) => {
            let start = t.start_time_ms.get();
            let interval = t.interval_ms.get();
            (0..t.number_of_repetitions.get())
                .map(|k| start + k as f64 * interval)
                .collect()
        }
        Timestamps::Explicit(t) => {
            let mut times = t.times_ms.clone();
            times.sort_by(f64::total_cmp);
            times
        }
    }
}

fn modulator_index(modulator: Neuromodulator) -> usize {
    match modulator {
        Neuromodulator::Dopamine => 0,
        Neuromodulator::Acetylcholine => 1,
        Neuromodulator::Serotonin => 2,
        Neuromodulator::Noradrenaline => 3,
    }
}

fn sample_distribution(distribution: &Distribution, rng: &mut Rng) -> f64 {
    match distribution {
        Distribution::Constant { value } => value.get(),
        Distribution::Uniform { low, high } => low.get() + (high.get() - low.get()) * rng.f64(),
        Distribution::Normal { mean, sd } => mean.get() + sd.get() * rng.normal(),
        Distribution::LogNormal { mean, sd } => {
            let (m, s) = (mean.get().max(1e-12), sd.get());
            let sigma2 = libm::log(1.0 + (s * s) / (m * m));
            let mu = libm::log(m) - 0.5 * sigma2;
            libm::exp(mu + libm::sqrt(sigma2) * rng.normal())
        }
        Distribution::Gamma { shape, scale } => rng.gamma(shape.get(), scale.get()),
        Distribution::Exponential { mean } => rng.exponential(mean.get()),
    }
}

/// Stable stream id for a named block.
fn stream_of(name: &str) -> u64 {
    // FNV-1a.
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in name.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

impl RunProgram {
    /// Compiles `spec` (one expanded run: every scan holds one value).
    /// `sets` are the resolved neuron sets; `rheobase_na` gives each
    /// neuron's rheobase for relative currents.
    pub fn compile(
        index: u32,
        spec: &ExperimentSpec,
        sets: BTreeMap<String, Vec<NeuronAddress>>,
        network_dt_ms: f64,
        rheobase_na: &dyn Fn(NeuronAddress) -> f64,
    ) -> Self {
        let init = &spec.initialise;
        let dt = init
            .dt_ms
            .as_ref()
            .map(|d| d.get())
            .unwrap_or(network_dt_ms)
            .max(1e-6);
        let to_step = |ms: f64| (ms.max(0.0) / dt).round() as u64;
        let steps = to_step(init.duration_ms.get()).max(1);
        let seed = init.random_seed.get();
        let empty = Vec::new();
        let set = |name: &str| sets.get(name).unwrap_or(&empty).clone();

        let windows = |delivery: &Delivery| -> Vec<(u64, u64)> {
            let Some(timestamps) = spec.timestamps.get(&delivery.timestamps) else {
                return Vec::new();
            };
            timestamps_ms(timestamps)
                .into_iter()
                .map(|t| t + delivery.timestamp_offset_ms.get())
                .filter(|t| *t < init.duration_ms.get())
                .map(|t| {
                    let start = to_step(t);
                    let end = to_step(t + delivery.duration_ms.get())
                        .max(start + 1)
                        .min(steps);
                    (start, end)
                })
                .collect()
        };

        let mut currents = Vec::new();
        let mut spikes = Vec::new();
        let mut replay: BTreeMap<u64, Vec<NeuronAddress>> = BTreeMap::new();
        let mut neuromod_windows = Vec::new();
        for (name, stimulus) in &spec.stimuli {
            let stream = stream_of(name);
            let mut rng = Rng::new(seed, stream);
            if let Stimulus::NeuromodulatorPulse(pulse) = stimulus {
                if let Some(timestamps) = spec.timestamps.get(&pulse.timestamps) {
                    for t in timestamps_ms(timestamps) {
                        let start = to_step(t);
                        let end = to_step(t + pulse.duration_ms.get())
                            .max(start + 1)
                            .min(steps);
                        neuromod_windows.push((
                            modulator_index(pulse.modulator),
                            pulse.level.get(),
                            start,
                            end,
                        ));
                    }
                }
                continue;
            }
            let Some(delivery) = stimulus.delivery() else {
                continue;
            };
            let neurons = set(&delivery.targeted);
            let windows = windows(delivery);
            let per_neuron = |scale: &Option<String>, rng: &mut Rng| -> Vec<f64> {
                let distribution = scale.as_ref().and_then(|d| spec.distributions.get(d));
                neurons
                    .iter()
                    .map(|_| {
                        distribution
                            .map(|d| sample_distribution(d, rng))
                            .unwrap_or(1.0)
                    })
                    .collect()
            };
            let rheobase = |neurons: &[NeuronAddress]| -> Vec<f64> {
                neurons.iter().map(|&n| rheobase_na(n)).collect()
            };
            let current = |waveform: Waveform, scales: Vec<f64>, rng: Rng| CurrentSource {
                noise_state: vec![f64::NAN; neurons.len()],
                neurons: neurons.clone(),
                scales,
                waveform,
                windows: windows.clone(),
                rng,
            };
            match stimulus {
                Stimulus::ConstantCurrent(s) => {
                    let scales = per_neuron(&s.per_neuron_scale, &mut rng);
                    currents.push(current(
                        Waveform::Constant(s.amplitude_na.get()),
                        scales,
                        rng,
                    ));
                }
                Stimulus::LinearCurrent(s) => {
                    let scales = per_neuron(&s.per_neuron_scale, &mut rng);
                    currents.push(current(
                        Waveform::Linear {
                            start: s.start_amplitude_na.get(),
                            end: s.end_amplitude_na.get(),
                        },
                        scales,
                        rng,
                    ));
                }
                Stimulus::PulseCurrent(s) => {
                    let scales = per_neuron(&s.per_neuron_scale, &mut rng);
                    currents.push(current(
                        Waveform::Pulse {
                            on: s.amplitude_na.get(),
                            off: 0.0,
                            width_ms: s.width_ms.get(),
                            period_ms: 1000.0 / s.frequency_hz.get().max(1e-9),
                        },
                        scales,
                        rng,
                    ));
                }
                Stimulus::SinusoidalCurrent(s) => currents.push(current(
                    Waveform::Sine {
                        amplitude: s.amplitude_na.get(),
                        frequency_hz: s.frequency_hz.get(),
                        offset: s.offset_na.get(),
                        phase_rad: s.phase_deg.get().to_radians(),
                    },
                    vec![1.0; neurons.len()],
                    rng,
                )),
                Stimulus::NoiseCurrent(s) => currents.push(current(
                    Waveform::Noise {
                        mean: s.mean_na.get(),
                        sd: s.sd_na.get(),
                        tau_ms: s.tau_ms.as_ref().map(|t| t.get()),
                    },
                    vec![1.0; neurons.len()],
                    rng,
                )),
                Stimulus::RelativeConstantCurrent(s) => currents.push(current(
                    Waveform::Constant(s.percentage_of_rheobase.get() / 100.0),
                    rheobase(&neurons),
                    rng,
                )),
                Stimulus::RelativeLinearCurrent(s) => currents.push(current(
                    Waveform::Linear {
                        start: s.start_percentage_of_rheobase.get() / 100.0,
                        end: s.end_percentage_of_rheobase.get() / 100.0,
                    },
                    rheobase(&neurons),
                    rng,
                )),
                Stimulus::RelativeNoiseCurrent(s) => currents.push(current(
                    Waveform::Noise {
                        mean: s.mean_percentage_of_rheobase.get() / 100.0,
                        sd: s.sd_percentage_of_rheobase.get() / 100.0,
                        tau_ms: s.tau_ms.as_ref().map(|t| t.get()),
                    },
                    rheobase(&neurons),
                    rng,
                )),
                Stimulus::PoissonSpikes(s) => spikes.push(SpikeSource {
                    neurons: neurons.clone(),
                    pattern: SpikePattern::Poisson {
                        rate_hz: s.rate_hz.get(),
                    },
                    windows: windows.clone(),
                    rng,
                }),
                Stimulus::SinusoidalPoissonSpikes(s) => spikes.push(SpikeSource {
                    neurons: neurons.clone(),
                    pattern: SpikePattern::SinusoidalPoisson {
                        min_hz: s.minimum_rate_hz.get(),
                        max_hz: s.maximum_rate_hz.get(),
                        frequency_hz: s.modulation_frequency_hz.get(),
                    },
                    windows: windows.clone(),
                    rng,
                }),
                Stimulus::RegularSpikes(s) => spikes.push(SpikeSource {
                    neurons: neurons.clone(),
                    pattern: SpikePattern::Regular {
                        period_steps: to_step(1000.0 / s.frequency_hz.get().max(1e-9)).max(1),
                    },
                    windows: windows.clone(),
                    rng,
                }),
                Stimulus::SynchronousSpikes(_) => spikes.push(SpikeSource {
                    neurons: neurons.clone(),
                    pattern: SpikePattern::Synchronous,
                    windows: windows.clone(),
                    rng,
                }),
                Stimulus::SpikeReplay(s) => {
                    for &(start, end) in &windows {
                        for spike in &s.spikes {
                            let step = start + to_step(spike.time_ms);
                            if step < end
                                && let Some(&neuron) = neurons.get(spike.neuron as usize)
                            {
                                replay.entry(step).or_default().push(neuron);
                            }
                        }
                    }
                }
                Stimulus::SensoryDrive(s) => {
                    // Drive only the afferents of the set.
                    let afferents: Vec<_> = neurons
                        .iter()
                        .copied()
                        .filter(|n| n.population == PopulationKind::Sensory)
                        .collect();
                    spikes.push(SpikeSource {
                        neurons: afferents,
                        pattern: SpikePattern::Poisson {
                            rate_hz: s.intensity.get() * s.max_rate_hz.get(),
                        },
                        windows: windows.clone(),
                        rng,
                    });
                }
                Stimulus::NeuromodulatorPulse(_) => {}
            }
        }

        let mut silence = Vec::new();
        let mut threshold_offsets = Vec::new();
        for manipulation in spec.neuronal_manipulations.values() {
            match manipulation {
                NeuronalManipulation::Silence(m) => {
                    let start = to_step(m.from_time_ms.get());
                    let end = m
                        .to_time_ms
                        .as_ref()
                        .map(|t| to_step(t.get()))
                        .unwrap_or(steps);
                    silence.push((set(&m.neuron_set), start, end.min(steps)));
                }
                NeuronalManipulation::ThresholdOffset(m) => {
                    for neuron in set(&m.neuron_set) {
                        threshold_offsets.push((neuron, m.offset_mv.get()));
                    }
                }
            }
        }
        let mut weight_events = Vec::new();
        let mut receptor_blocks = Vec::new();
        for manipulation in spec.synaptic_manipulations.values() {
            match manipulation {
                SynapticManipulation::ScaleWeights(m) => weight_events.push(WeightEvent {
                    step: to_step(m.from_time_ms.get()),
                    source: set(&m.source_neuron_set),
                    target: set(&m.target_neuron_set),
                    factor: m.factor.get(),
                }),
                SynapticManipulation::Disconnect(m) => weight_events.push(WeightEvent {
                    step: to_step(m.from_time_ms.get()),
                    source: set(&m.source_neuron_set),
                    target: set(&m.target_neuron_set),
                    factor: 0.0,
                }),
                SynapticManipulation::ReceptorBlock(m) => {
                    receptor_blocks.push(ReceptorBlockEvent {
                        step: to_step(m.from_time_ms.get()),
                        neurons: set(&m.neuron_set),
                        receptor: m.receptor,
                        fraction: m.fraction_blocked.get(),
                    })
                }
            }
        }

        let every = |ms: f64| ((ms / dt).round() as u64).max(1);
        let mut recordings = Vec::new();
        for (name, recording) in &spec.recordings {
            match recording {
                Recording::Spikes(r) => {
                    let neurons = set(&r.neuron_set);
                    let slots = neurons.iter().enumerate().map(|(i, n)| (*n, i)).collect();
                    recordings.push(RecordingPlan::Spikes {
                        name: name.clone(),
                        slots,
                        data: SpikeData {
                            times_ms: vec![Vec::new(); neurons.len()],
                            neurons,
                        },
                    });
                }
                Recording::Voltage(r) => {
                    let mut neurons = set(&r.neuron_set);
                    neurons.retain(|n| n.population != PopulationKind::Sensory);
                    neurons.truncate(r.max_neurons as usize);
                    let step_every = every(r.dt_ms.get());
                    recordings.push(RecordingPlan::Trace {
                        name: name.clone(),
                        every: step_every,
                        receptor: None,
                        data: TraceData {
                            unit: "mV".into(),
                            dt_ms: step_every as f64 * dt,
                            values: vec![Vec::new(); neurons.len()],
                            neurons,
                        },
                    });
                }
                Recording::SynapticCurrent(r) => {
                    let mut neurons = set(&r.neuron_set);
                    neurons.retain(|n| n.population != PopulationKind::Sensory);
                    neurons.truncate(r.max_neurons as usize);
                    let step_every = every(r.dt_ms.get());
                    recordings.push(RecordingPlan::Trace {
                        name: name.clone(),
                        every: step_every,
                        receptor: Some(r.receptor),
                        data: TraceData {
                            unit: "engine receptor state".into(),
                            dt_ms: step_every as f64 * dt,
                            values: vec![Vec::new(); neurons.len()],
                            neurons,
                        },
                    });
                }
                Recording::Neuromodulators(r) => {
                    let step_every = every(r.dt_ms.get());
                    recordings.push(RecordingPlan::Neuromodulators {
                        name: name.clone(),
                        every: step_every,
                        data: NeuromodulatorTrace {
                            dt_ms: step_every as f64 * dt,
                            ..NeuromodulatorTrace::default()
                        },
                    });
                }
                Recording::PopulationRate(r) => {
                    let members: HashMap<NeuronAddress, ()> =
                        set(&r.neuron_set).into_iter().map(|n| (n, ())).collect();
                    let bin_steps = every(r.bin_ms.get());
                    recordings.push(RecordingPlan::Rate {
                        name: name.clone(),
                        bin_steps,
                        data: RateSeries {
                            bin_ms: bin_steps as f64 * dt,
                            neurons: members.len() as u32,
                            rate_hz: Vec::new(),
                        },
                        members,
                        count: 0,
                    });
                }
                Recording::RobotTelemetry(_) => {}
            }
        }

        Self {
            index,
            dt_ms: dt,
            development_steps: to_step(init.development_ms.get()),
            steps,
            seed,
            v_init_mv: init.v_init_mv.as_ref().map(|v| v.get()),
            capacitance_pf: init
                .membrane_capacitance_pf
                .as_ref()
                .map(|c| c.get())
                .unwrap_or(DEFAULT_CAPACITANCE_PF),
            initial_neuromodulators: [
                init.neuromodulators.dopamine.as_ref().map(|v| v.get()),
                init.neuromodulators.acetylcholine.as_ref().map(|v| v.get()),
                init.neuromodulators.serotonin.as_ref().map(|v| v.get()),
                init.neuromodulators.noradrenaline.as_ref().map(|v| v.get()),
            ],
            threshold_offsets,
            sets,
            currents,
            spikes,
            replay,
            neuromod_windows,
            silence,
            weight_events,
            receptor_blocks,
            recordings,
            recorded_bytes: 0,
            max_result_bytes: u64::MAX,
            result_budget_exceeded: false,
        }
    }

    /// Membrane voltage change (mV) of a current over one step:
    /// dV = I dt / C, with I in nA, dt in ms and C in pF.
    pub fn voltage_increment_mv(&self, current_na: f64) -> f64 {
        1000.0 * current_na * self.dt_ms / self.capacitance_pf
    }

    /// Fills `out` with the inputs of experiment step `step` (0-based,
    /// after development).
    pub fn inputs(&mut self, step: u64, out: &mut StepInputs) {
        out.clear();
        let dt = self.dt_ms;
        for source in &mut self.currents {
            let Some(&(start, end)) = source.windows.iter().find(|(s, e)| step >= *s && step < *e)
            else {
                continue;
            };
            let at = At {
                t_ms: (step - start) as f64 * dt,
                length_ms: (end - start) as f64 * dt,
                since_ms: dt,
                step_ms: dt,
                edge_ms: 0.0,
            };
            for (i, neuron) in source.neurons.iter().enumerate() {
                let value = source
                    .waveform
                    .sample(at, &mut source.noise_state[i], &mut source.rng);
                *out.current_na.entry(*neuron).or_insert(0.0) += value * source.scales[i];
            }
        }
        for source in &mut self.spikes {
            let Some(&(start, _)) = source.windows.iter().find(|(s, e)| step >= *s && step < *e)
            else {
                continue;
            };
            let t_ms = (step - start) as f64 * dt;
            for &neuron in &source.neurons {
                let fire = match &source.pattern {
                    SpikePattern::Poisson { rate_hz } => {
                        source.rng.f64() < spike_probability(*rate_hz, dt)
                    }
                    SpikePattern::SinusoidalPoisson {
                        min_hz,
                        max_hz,
                        frequency_hz,
                    } => {
                        let phase = libm::sin(std::f64::consts::TAU * frequency_hz * t_ms / 1000.0);
                        let rate = min_hz + (max_hz - min_hz) * 0.5 * (1.0 + phase);
                        source.rng.f64() < spike_probability(rate, dt)
                    }
                    SpikePattern::Regular { period_steps } => {
                        (step - start).is_multiple_of(*period_steps)
                    }
                    SpikePattern::Synchronous => step == start,
                };
                if fire {
                    push_spike(out, neuron);
                }
            }
        }
        if let Some(replayed) = self.replay.get(&step) {
            for &neuron in replayed {
                push_spike(out, neuron);
            }
        }
        for &(index, level, start, end) in &self.neuromod_windows {
            if step >= start && step < end {
                out.neuromodulators[index] = Some(level);
            }
        }
        for (neurons, start, end) in &self.silence {
            if step >= *start && step < *end {
                out.clamp_mv
                    .extend(neurons.iter().map(|n| (*n, SILENCE_MV)));
            }
        }
        for event in &self.weight_events {
            if event.step == step {
                out.weight_events.push(event.clone());
            }
        }
        for event in &self.receptor_blocks {
            if event.step == step {
                out.receptor_blocks.push(event.clone());
            }
        }
        out.sensory_spikes.sort_unstable();
        out.sensory_spikes.dedup();
        out.forced_spikes.sort_unstable();
        out.forced_spikes.dedup();
    }

    /// Caps the bytes this run may record. Once reached, recording stops
    /// (memory stays bounded) and [`Self::result_budget_exceeded`] turns
    /// true so the executor can end the run with `QuotaExceeded`.
    pub fn set_result_budget(&mut self, max_bytes: u64) {
        self.max_result_bytes = max_bytes;
    }

    pub fn result_budget_exceeded(&self) -> bool {
        self.result_budget_exceeded
    }

    pub fn recorded_bytes(&self) -> u64 {
        self.recorded_bytes
    }

    /// Records experiment step `step`: `spikes` are every neuron that fired
    /// in it (afferents included).
    pub fn record(&mut self, step: u64, probe: &dyn Probe, spikes: &[NeuronAddress]) {
        if self.result_budget_exceeded {
            return;
        }
        let t_ms = step as f64 * self.dt_ms;
        let mut added: u64 = 0;
        for plan in &mut self.recordings {
            match plan {
                RecordingPlan::Spikes { slots, data, .. } => {
                    for neuron in spikes {
                        if let Some(&slot) = slots.get(neuron) {
                            data.times_ms[slot].push(t_ms as f32);
                            added += 4;
                        }
                    }
                }
                RecordingPlan::Trace {
                    every,
                    receptor,
                    data,
                    ..
                } => {
                    if step.is_multiple_of(*every) {
                        for (i, neuron) in data.neurons.iter().enumerate() {
                            let value = match receptor {
                                None => probe.voltage_mv(*neuron),
                                Some(r) => probe.synaptic(*neuron, *r),
                            };
                            data.values[i].push(value as f32);
                        }
                        added += 4 * data.neurons.len() as u64;
                    }
                }
                RecordingPlan::Neuromodulators { every, data, .. } => {
                    if step.is_multiple_of(*every) {
                        let levels = probe.neuromodulators();
                        data.dopamine.push(levels[0] as f32);
                        data.acetylcholine.push(levels[1] as f32);
                        data.serotonin.push(levels[2] as f32);
                        data.noradrenaline.push(levels[3] as f32);
                        added += 16;
                    }
                }
                RecordingPlan::Rate {
                    bin_steps,
                    members,
                    count,
                    data,
                    ..
                } => {
                    *count += spikes.iter().filter(|n| members.contains_key(n)).count() as u64;
                    if (step + 1).is_multiple_of(*bin_steps) {
                        let seconds = data.bin_ms / 1000.0;
                        let rate = *count as f64 / (data.neurons.max(1) as f64 * seconds);
                        data.rate_hz.push(rate as f32);
                        added += 4;
                        *count = 0;
                    }
                }
            }
        }
        self.recorded_bytes = self.recorded_bytes.saturating_add(added);
        if self.recorded_bytes >= self.max_result_bytes {
            self.result_budget_exceeded = true;
        }
    }

    /// Moves the recordings into run artefacts.
    pub fn take_recordings(&mut self, artefacts: &mut RunArtefacts) {
        for plan in self.recordings.drain(..) {
            match plan {
                RecordingPlan::Spikes { name, data, .. } => {
                    artefacts.spikes.insert(name, data);
                }
                RecordingPlan::Trace { name, data, .. } => {
                    artefacts.traces.insert(name, data);
                }
                RecordingPlan::Neuromodulators { name, data, .. } => {
                    artefacts.neuromodulators.insert(name, data);
                }
                RecordingPlan::Rate { name, data, .. } => {
                    artefacts.rates.insert(name, data);
                }
            }
        }
    }
}

fn push_spike(out: &mut StepInputs, neuron: NeuronAddress) {
    if neuron.population == PopulationKind::Sensory {
        out.sensory_spikes.push(neuron.index);
    } else {
        out.forced_spikes.push(neuron);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::campaign::expand;
    use crate::network::{NeuronLayout, resolve_sets};

    fn layout() -> NeuronLayout {
        NeuronLayout {
            sensory: 4,
            hidden_layers: vec![2],
            output: 1,
            ..NeuronLayout::default()
        }
    }

    fn program(spec: serde_json::Value, run: usize) -> RunProgram {
        let spec: ExperimentSpec = serde_json::from_value(spec).unwrap();
        let runs = expand(&spec, 64).unwrap();
        let sets = resolve_sets(&runs[run].spec.neuron_sets, &layout()).unwrap();
        RunProgram::compile(run as u32, &runs[run].spec, sets, 1.0, &|_| 0.4)
    }

    #[test]
    fn currents_respect_windows_and_relative_scaling() {
        let mut p = program(
            serde_json::json!({
                "info": {"title": "t"},
                "initialise": {"network": {"kind": "template", "template": "single_cell"}, "duration_ms": 100, "dt_ms": 1},
                "neuron_sets": {"h": {"type": "population", "population": "hidden"}},
                "timestamps": {"t": {"type": "single", "start_time_ms": 10}},
                "stimuli": {"rel": {"type": "relative_constant_current", "percentage_of_rheobase": 200,
                    "delivery": {"targeted": "h", "timestamps": "t", "duration_ms": 20}}}
            }),
            0,
        );
        let mut inputs = StepInputs::default();
        p.inputs(9, &mut inputs);
        assert!(inputs.current_na.is_empty());
        p.inputs(10, &mut inputs);
        let hidden0 = NeuronAddress::new(PopulationKind::Hidden, 0);
        assert!((inputs.current_na[&hidden0] - 0.8).abs() < 1e-12);
        p.inputs(30, &mut inputs);
        assert!(inputs.current_na.is_empty());
        // 0.8 nA for 1 ms into 100 pF is 8 mV.
        assert!((p.voltage_increment_mv(0.8) - 8.0).abs() < 1e-12);
    }

    #[test]
    fn poisson_rates_and_reruns_are_reproducible() {
        let spec = serde_json::json!({
            "info": {"title": "t"},
            "initialise": {"network": {"kind": "template", "template": "x"}, "duration_ms": 10000, "random_seed": 3},
            "neuron_sets": {"s": {"type": "population", "population": "sensory"}},
            "timestamps": {"t": {"type": "single", "start_time_ms": 0}},
            "stimuli": {"p": {"type": "poisson_spikes", "rate_hz": [50, 150],
                "delivery": {"targeted": "s", "timestamps": "t", "duration_ms": 10000}}}
        });
        let count = |run: usize| {
            let mut p = program(spec.clone(), run);
            let mut inputs = StepInputs::default();
            let mut total = 0usize;
            let mut trace = Vec::new();
            for step in 0..p.steps {
                p.inputs(step, &mut inputs);
                total += inputs.sensory_spikes.len();
                if step < 50 {
                    trace.extend(inputs.sensory_spikes.iter().copied());
                }
            }
            (total, trace)
        };
        let (low, trace_a) = count(0);
        let (high, _) = count(1);
        let (_, trace_b) = count(0);
        // 4 afferents for 10 s: about 2,000 and 6,000 spikes.
        assert!((1700..2300).contains(&low), "{low}");
        assert!((5300..6700).contains(&high), "{high}");
        assert_eq!(trace_a, trace_b);
    }

    /// Every current and spike stimulus, bit for bit. The digest was taken
    /// before the waveforms moved into their own module; a change here means
    /// that reruns of stored experiments no longer give the same input.
    #[test]
    fn stimuli_keep_their_samples_bit_for_bit() {
        use sha2::{Digest, Sha256};
        let delivery = serde_json::json!({"targeted": "h", "timestamps": "t", "duration_ms": 70});
        let mut stimuli = serde_json::Map::new();
        for (name, mut stimulus) in [
            (
                "constant",
                serde_json::json!({"type": "constant_current", "amplitude_na": 0.3, "per_neuron_scale": "d"}),
            ),
            (
                "linear",
                serde_json::json!({"type": "linear_current", "start_amplitude_na": -0.1, "end_amplitude_na": 0.7}),
            ),
            (
                "pulse",
                serde_json::json!({"type": "pulse_current", "amplitude_na": 0.2, "width_ms": 3.3, "frequency_hz": 70}),
            ),
            (
                "sine",
                serde_json::json!({"type": "sinusoidal_current", "amplitude_na": 0.4, "frequency_hz": 13, "offset_na": 0.05, "phase_deg": 30}),
            ),
            (
                "white",
                serde_json::json!({"type": "noise_current", "mean_na": 0.1, "sd_na": 0.2}),
            ),
            (
                "ou",
                serde_json::json!({"type": "noise_current", "mean_na": 0.1, "sd_na": 0.2, "tau_ms": 4}),
            ),
            (
                "rel",
                serde_json::json!({"type": "relative_constant_current", "percentage_of_rheobase": 120}),
            ),
            (
                "rel_linear",
                serde_json::json!({"type": "relative_linear_current", "start_percentage_of_rheobase": 10, "end_percentage_of_rheobase": 90}),
            ),
            (
                "rel_noise",
                serde_json::json!({"type": "relative_noise_current", "mean_percentage_of_rheobase": 10, "sd_percentage_of_rheobase": 5, "tau_ms": 7}),
            ),
            (
                "poisson",
                serde_json::json!({"type": "poisson_spikes", "rate_hz": 90}),
            ),
            (
                "sine_poisson",
                serde_json::json!({"type": "sinusoidal_poisson_spikes", "minimum_rate_hz": 5, "maximum_rate_hz": 200, "modulation_frequency_hz": 9}),
            ),
            (
                "regular",
                serde_json::json!({"type": "regular_spikes", "frequency_hz": 30}),
            ),
        ] {
            stimulus["delivery"] = delivery.clone();
            stimuli.insert(name.into(), stimulus);
        }
        let spec: ExperimentSpec = serde_json::from_value(serde_json::json!({
            "info": {"title": "t"},
            "initialise": {"network": {"kind": "template", "template": "x"}, "duration_ms": 200, "random_seed": 9},
            "neuron_sets": {"h": {"type": "population", "population": "hidden"}},
            "distributions": {"d": {"type": "normal", "mean": 1, "sd": 0.2}},
            "timestamps": {"t": {"type": "regular", "start_time_ms": 3, "interval_ms": 90, "number_of_repetitions": 2}},
            "stimuli": stimuli
        }))
        .unwrap();
        let runs = expand(&spec, 64).unwrap();
        let mut digest = Sha256::new();
        let mut spikes = 0;
        for dt in [1.0, 0.5, 0.1, 0.3] {
            let sets = resolve_sets(&runs[0].spec.neuron_sets, &layout()).unwrap();
            let mut p =
                RunProgram::compile(0, &runs[0].spec, sets, dt, &|n| 0.4 + f64::from(n.index));
            let mut inputs = StepInputs::default();
            for step in 0..p.steps {
                p.inputs(step, &mut inputs);
                for index in 0..2 {
                    let hidden = NeuronAddress::new(PopulationKind::Hidden, index);
                    if let Some(current) = inputs.current_na.get(&hidden) {
                        digest.update(current.to_bits().to_le_bytes());
                    }
                }
                for neuron in &inputs.forced_spikes {
                    digest.update(step.to_le_bytes());
                    digest.update(neuron.index.to_le_bytes());
                    spikes += 1;
                }
            }
        }
        assert!(spikes > 100, "{spikes}");
        assert_eq!(hex::encode(digest.finalize()), GOLDEN_STIMULI);
    }

    const GOLDEN_STIMULI: &str = "e58b6e0bf5ed8e22b121addbc2feb67c0c74e2692776532a5cb624f37a2a1aad";
}
