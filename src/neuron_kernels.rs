// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Pure deterministic CPU neuron-transition kernels.
//!
//! These functions contain no runner, transport, or scheduling state.  A
//! caller supplies the complete pre-transition state and receives the next
//! state in one value, which makes serial and parallel CPU execution use the
//! same numerical reference.  Device kernels are deliberately not routed
//! through this module until their equivalence gate is complete.

use crate::aarnn::dynamics::{
    DEFAULT_EXCITATORY_REVERSAL_MV, DEFAULT_INHIBITORY_REVERSAL_MV, SynapticChannels,
};
use crate::config::{AarnnBioParams, InhibitoryWeightReference, IzhikevichParams, LIFParams};

/// Result of one LIF transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct LifTransition {
    pub voltage: f64,
    pub refractory: i32,
    pub fired: bool,
}

/// Apply one deterministic LIF transition from captured pre-state.
#[inline]
pub(crate) fn lif_transition(
    old_voltage: f64,
    old_refractory: i32,
    current: f64,
    decay: f64,
    params: LIFParams,
) -> LifTransition {
    let voltage = (old_voltage * decay + current).clamp(-5.0, 5.0);
    let fired = old_refractory <= 0 && voltage >= params.v_th;
    if fired {
        LifTransition {
            voltage: params.v_reset,
            refractory: params.refractory as i32,
            fired: true,
        }
    } else {
        LifTransition {
            voltage,
            refractory: (old_refractory - 1).max(0),
            fired: false,
        }
    }
}

/// Result of one Izhikevich/AARNN transition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct IzhTransition {
    pub voltage: f64,
    pub recovery: f64,
    pub threshold_offset: f64,
    pub refractory: i32,
    pub fired: bool,
    pub unstable: bool,
}

#[inline]
fn sanitize_current(value: f64) -> f64 {
    if value.is_finite() { value } else { 0.0 }
}

/// Shift (mV) of a cell's intrinsic voltage frame
/// (`IzhikevichParams::v_shift_mv`; 0 when unset or not finite).
#[inline]
pub(crate) fn izh_frame_shift_mv(params: IzhikevichParams) -> f64 {
    if params.v_shift_mv.is_finite() {
        params.v_shift_mv
    } else {
        0.0
    }
}

/// The state is held inside a sanity envelope around the cell's frame: `v`
/// is absolute (shifted by [`izh_frame_shift_mv`]), `u` is in the intrinsic
/// frame (`u = b (v - shift)` at rest), so with no shift this is the
/// unshifted envelope exactly.
#[inline]
fn sanitize_state(v: f64, u: f64, params: IzhikevichParams) -> (f64, f64, bool) {
    let shift = izh_frame_shift_mv(params);
    let reset = if params.membrane_reset_potential_c.is_finite() {
        params.membrane_reset_potential_c
    } else {
        -65.0
    };
    let rest_v = reset + shift;
    let rest_u = params.recovery_sensitivity_b * reset;
    if !v.is_finite() || !u.is_finite() {
        return (rest_v, rest_u, true);
    }
    let v_min = (rest_v - 120.0).min(-150.0 + shift);
    let v_max = (params.v_th + shift + 80.0).max(40.0 + shift);
    let u_min = (rest_u - 400.0).min(-600.0);
    let u_max = (rest_u + 400.0).max(600.0);
    (v.clamp(v_min, v_max), u.clamp(u_min, u_max), false)
}

/// Largest Izhikevich integration sub-step (ms).
///
/// Izhikevich (2003) integrates `v` in 0.5 ms steps "for numerical
/// stability"; a single forward-Euler step of the quadratic membrane at
/// 1 ms overshoots the saddle-node and inflates firing rates. Transitions
/// with a larger `dt` are split into equal sub-steps no longer than this.
pub(crate) const IZH_MAX_SUBSTEP_MS: f64 = 0.5;

/// Number of equal Euler sub-steps used for one transition of length `dt`.
#[inline]
pub(crate) fn izh_substeps(dt: f64) -> u32 {
    if !(dt.is_finite() && dt > 0.0) {
        return 1;
    }
    ((dt / IZH_MAX_SUBSTEP_MS).ceil() as u32).clamp(1, 64)
}

/// Stable resting state `(v*, u*)` of an unstimulated Izhikevich neuron.
///
/// Solves `0.04 v^2 + (5 - b) v + 140 = 0` with `u = b v` and returns the
/// lower (stable) root. Presets without a real fixed point (e.g. `P`, which
/// is tonically active) fall back to `(c, b c)`.
///
/// A cell with a measured resting potential (`IzhikevichParams::rest_mv`,
/// set with its frame shift) rests there, with `u` in its intrinsic frame.
pub fn izh_resting_state(params: IzhikevichParams) -> (f64, f64) {
    if let Some(rest) = params.rest_mv.filter(|r| r.is_finite()) {
        return (
            rest,
            params.recovery_sensitivity_b * (rest - izh_frame_shift_mv(params)),
        );
    }
    let b = params.recovery_sensitivity_b;
    let c = if params.membrane_reset_potential_c.is_finite() {
        params.membrane_reset_potential_c
    } else {
        -65.0
    };
    let k = 5.0 - b;
    let disc = k * k - 4.0 * 0.04 * 140.0;
    if !(b.is_finite() && disc.is_finite()) || disc < 0.0 {
        return (c, b * c);
    }
    let v = (-k - disc.sqrt()) / (2.0 * 0.04);
    (v, b * v)
}

/// Stable resting potential (mV) of an unstimulated cell of `params`'
/// preset, in the preset's own frame, held at threshold offset `x` (the
/// hyperpolarising current the adaptive threshold subtracts): the lower
/// root of `0.04 v^2 + (5 - b) v + 140 - x = 0`. `None` when the nullclines
/// do not cross (a pacemaker, or an offset past the saddle-node).
pub fn izh_resting_root_mv(params: IzhikevichParams, x: f64) -> Option<f64> {
    let k = 5.0 - params.recovery_sensitivity_b;
    let disc = k * k - 4.0 * 0.04 * (140.0 - x);
    (k.is_finite() && disc.is_finite() && disc >= 0.0).then(|| (-k - disc.sqrt()) / (2.0 * 0.04))
}

/// One semi-implicit (backward Euler in the conductance term) sub-step of
/// length `h` of `dv/dt = f + GE - G v`, where `f` is the explicit
/// (intrinsic plus current-based) part and `(G, GE)` the synaptic
/// conductance and conductance-weighted reversal (see
/// [`SynapticChannels::conductance`]). With `f = 0` the result is a convex
/// combination of `v` and `GE / G`, so no conductance drives the membrane
/// past the reversal it relaxes towards, whatever its size.
#[inline]
pub(crate) fn conductance_substep(v: f64, h: f64, f: f64, g: f64, ge: f64) -> f64 {
    (v + h * f + h * ge) / (1.0 + h * g)
}

/// Synaptic reference potential (mV) of an Izhikevich cell type: the
/// potential at which a synaptic weight is the current its synapse carries,
/// so the conductance is `g = I / |E - V_ref|` (see [`SynapticChannels`]).
///
/// It is the cell type's intrinsic resting potential, the stable root of
/// `0.04 v^2 + (5 - b) v + 140 = 0` (`u = b v`) with no input: a unitary
/// EPSP or IPSP is a property of the synapse, its conductance and reversal,
/// measured from rest, and does not change with the cell's tonic input, so
/// a cell held hyperpolarised or depolarised by a tonic current keeps each
/// synapse's conductance (its driving force, `E - V`, changes instead, as
/// in a neuron). A preset with no resting state (`P`, a pacemaker: the
/// nullclines do not cross) is referred to the saddle-node potential
/// `-(5 - b) / 0.08`, the bottleneck near which the trajectory spends most
/// of each interspike interval (Strogatz 1994; Izhikevich 2007, ch. 3).
/// That is where the two roots merge at the bifurcation, so the reference
/// is continuous in the parameters and constant for a preset.
///
/// A cell with a measured resting potential (`IzhikevichParams::rest_mv`)
/// is referred to it: that is its intrinsic rest.
pub(crate) fn izh_synaptic_reference_mv(params: IzhikevichParams) -> f64 {
    if let Some(rest) = params.rest_mv.filter(|r| r.is_finite()) {
        return rest;
    }
    let k = 5.0 - params.recovery_sensitivity_b;
    let disc = k * k - 4.0 * 0.04 * 140.0;
    if !(k.is_finite() && disc.is_finite()) {
        return izh_resting_state(params).0;
    }
    (-k - disc.max(0.0).sqrt()) / (2.0 * 0.04)
}

/// `(G, GE)` of synaptic channels for an Izhikevich cell with `params`:
/// referred to the cell type's synaptic reference potential
/// ([`izh_synaptic_reference_mv`]), with its configured reversals or the
/// defaults. Non-finite results become no conductance.
#[inline]
pub(crate) fn izh_synaptic_conductance(
    channels: SynapticChannels,
    params: IzhikevichParams,
) -> (f64, f64) {
    let reference = izh_synaptic_reference_mv(params);
    let finite = |x: Option<f64>, d: f64| x.filter(|v| v.is_finite()).unwrap_or(d);
    let (g, ge) = channels.conductance_with(
        reference,
        finite(params.exc_reversal_mv, DEFAULT_EXCITATORY_REVERSAL_MV),
        finite(params.inh_reversal_mv, DEFAULT_INHIBITORY_REVERSAL_MV),
        params.inh_weight_reference,
    );
    if g.is_finite() && ge.is_finite() && g >= 0.0 {
        (g, ge)
    } else {
        (0.0, 0.0)
    }
}

/// Integrate one transition of length `params.dt`.
///
/// Returns `(v, u, unstable, crossed)`: `crossed` is set as soon as a
/// sub-step reaches `peak`, and integration stops there so the reset is not
/// applied to an over-integrated state. `syn` is the synaptic conductance
/// `(G, GE)`: the channels of separate synaptic integration, or the net
/// integration's inhibitory channel (a cell type's
/// `inhibitory_reversal_mv`). None: all input is in `current`, the legacy
/// current-based form, unchanged.
#[inline]
fn integrate(
    old_voltage: f64,
    old_recovery: f64,
    current: f64,
    syn: Option<(f64, f64)>,
    params: IzhikevichParams,
    peak: f64,
) -> (f64, f64, bool, bool) {
    let (mut v, mut u, reset0) = sanitize_state(old_voltage, old_recovery, params);
    let current = sanitize_current(current);
    // The intrinsic terms act on the potential in the cell's own frame (no
    // shift: `v - 0.0` is `v` exactly); the conductances act on the
    // absolute potential.
    let shift = izh_frame_shift_mv(params);
    let n = izh_substeps(params.dt);
    let h = params.dt / f64::from(n);
    let mut unstable = reset0;
    let mut crossed = false;
    if let Some((g, ge)) = syn {
        // The chemical synapses are conductances held over the transition
        // (the Mg2+ block at the starting potential), integrated
        // semi-implicitly in every sub-step: forward Euler of a large
        // inhibitory transient overshoots below the quadratic's lower root,
        // where the membrane catapults back up into a spike; the implicit
        // conductance term is unconditionally stable and v relaxes towards
        // the reversal, never past it. `current` holds only the
        // current-based input (electrical coupling, tonic, dendritic, the
        // adaptive-threshold offset), which stays a current.
        for _ in 0..n {
            let w = v - shift;
            let f = 0.04 * w * w + 5.0 * w + 140.0 - u + current;
            let next_v = conductance_substep(v, h, f, g, ge);
            let next_u = u + h
                * (params.recovery_time_constant_a
                    * (params.recovery_sensitivity_b * (next_v - shift) - u));
            let (sv, su, reset) = sanitize_state(next_v, next_u, params);
            v = sv;
            u = su;
            unstable |= reset;
            if unstable {
                break;
            }
            if v >= peak {
                crossed = true;
                break;
            }
        }
        return (v, u, unstable, crossed);
    }
    for _ in 0..n {
        let w = v - shift;
        let next_v = v + h * (0.04 * w * w + 5.0 * w + 140.0 - u + current);
        let next_u = u + h
            * (params.recovery_time_constant_a
                * (params.recovery_sensitivity_b * (next_v - shift) - u));
        let (sv, su, reset) = sanitize_state(next_v, next_u, params);
        v = sv;
        u = su;
        unstable |= reset;
        if unstable {
            break;
        }
        if v >= peak {
            crossed = true;
            break;
        }
    }
    (v, u, unstable, crossed)
}

/// Apply one deterministic Izhikevich/AARNN transition.
///
/// `adaptive_threshold` selects whether the supplied threshold offset is used
/// and updated. The offset is an adaptation variable in membrane-current
/// units that is subtracted from the input: raising it raises rheobase and
/// lowers the firing rate. (Shifting only the +30 mV spike-peak test, as
/// before, had no measurable effect because Izhikevich spike initiation is
/// set by the saddle-node near -50 mV.) `old_refractory` is `None` when the
/// model has no additional refractory state. The returned refractory value is
/// still deterministic (`0` when the state is disabled), which keeps serial
/// and parallel result collection uniform.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn izh_transition(
    old_voltage: f64,
    old_recovery: f64,
    current: f64,
    params: IzhikevichParams,
    threshold_offset: f64,
    adaptive_threshold: bool,
    threshold_increment: f64,
    threshold_min: f64,
    threshold_max: f64,
    old_refractory: Option<i32>,
    refractory_steps: i32,
) -> IzhTransition {
    izh_transition_syn(
        old_voltage,
        old_recovery,
        current,
        None,
        params,
        threshold_offset,
        adaptive_threshold,
        threshold_increment,
        threshold_min,
        threshold_max,
        old_refractory,
        refractory_steps,
    )
}

/// [`izh_transition`] with the chemical synaptic input of separate
/// synaptic integration as channels (`syn`), integrated as conductances
/// (see [`izh_synaptic_conductance`]); `current` then holds the rest of the
/// input. `syn = None` is [`izh_transition`] exactly.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn izh_transition_syn(
    old_voltage: f64,
    old_recovery: f64,
    current: f64,
    syn: Option<SynapticChannels>,
    params: IzhikevichParams,
    threshold_offset: f64,
    adaptive_threshold: bool,
    threshold_increment: f64,
    threshold_min: f64,
    threshold_max: f64,
    old_refractory: Option<i32>,
    refractory_steps: i32,
) -> IzhTransition {
    let input_threshold_offset = threshold_offset;
    let threshold_offset = if adaptive_threshold {
        input_threshold_offset.clamp(threshold_min, threshold_max)
    } else {
        0.0
    };
    let (voltage, recovery, unstable, crossed) = integrate(
        old_voltage,
        old_recovery,
        current - threshold_offset,
        syn.map(|c| izh_synaptic_conductance(c, params)),
        params,
        params.v_th + izh_frame_shift_mv(params),
    );
    let blocked_by_refractory = old_refractory.is_some_and(|value| value > 0);
    let fired = !unstable && !blocked_by_refractory && crossed;
    let reset = params.membrane_reset_potential_c + izh_frame_shift_mv(params);
    let (next_voltage, next_recovery) = if fired {
        (reset, recovery + params.recovery_increment_d)
    } else if crossed {
        // A refractory-blocked crossing still resets the spike upstroke so
        // the membrane cannot sit above the peak.
        (reset, recovery)
    } else {
        (voltage, recovery)
    };
    let next_threshold_offset = if adaptive_threshold && fired {
        (input_threshold_offset + threshold_increment).clamp(threshold_min, threshold_max)
    } else {
        threshold_offset
    };
    let next_refractory = match old_refractory {
        Some(_) if fired => refractory_steps,
        Some(value) => (value - 1).max(0),
        None => 0,
    };
    IzhTransition {
        voltage: next_voltage,
        recovery: next_recovery,
        threshold_offset: next_threshold_offset,
        refractory: next_refractory,
        fired,
        unstable,
    }
}

/// Parameters of a graded (non-spiking) membrane; see `AarnnBioParams`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct GradedParams {
    pub tau_ms: f64,
    pub v_rest: f64,
    pub input_resistance: f64,
    pub release_v_half: f64,
    pub release_slope: f64,
    pub release_max_hz: f64,
    pub plateau_mv: f64,
    pub plateau_v_half: f64,
    pub plateau_slope: f64,
    pub e_exc: f64,
    pub e_inh: f64,
    pub inh_weight_reference: InhibitoryWeightReference,
}

impl GradedParams {
    /// Sanitised parameters of one graded cell, or `None` when it spikes.
    pub(crate) fn from_bio(bio: &AarnnBioParams) -> Option<Self> {
        if !bio.graded_enabled {
            return None;
        }
        let finite = |v: f64, d: f64| if v.is_finite() { v } else { d };
        let v_rest = finite(bio.graded_v_rest_mv, -70.0);
        Some(Self {
            tau_ms: finite(bio.graded_tau_ms, 30.0).max(0.1),
            v_rest,
            input_resistance: finite(bio.graded_input_resistance, 5.0).max(0.0),
            release_v_half: finite(bio.graded_release_v_half_mv, -50.0),
            release_slope: finite(bio.graded_release_slope_mv, 5.0).max(0.1),
            release_max_hz: finite(bio.graded_release_max_hz, 50.0).max(0.0),
            plateau_mv: finite(bio.graded_plateau_mv, 0.0).max(0.0),
            plateau_v_half: finite(bio.graded_plateau_v_half_mv, -55.0),
            plateau_slope: finite(bio.graded_plateau_slope_mv, 3.0).max(0.1),
            e_exc: finite(bio.graded_e_exc_mv, 0.0).max(v_rest + 1.0),
            e_inh: finite(bio.graded_e_inh_mv, -80.0).min(v_rest - 1.0),
            inh_weight_reference: bio.inhibitory_weight_reference,
        })
    }

    /// The regenerative current can hold a second stable state when its
    /// steepest slope exceeds the leak (`plateau / (4 slope) > 1`).
    pub(crate) fn is_bistable(&self) -> bool {
        self.plateau_mv > 4.0 * self.plateau_slope
    }
}

#[inline]
fn logistic(x: f64) -> f64 {
    1.0 / (1.0 + libm::exp(-x.clamp(-60.0, 60.0)))
}

/// Plateau depolarisation (mV) at `v`; zero at rest so rest stays a fixed
/// point whatever the plateau strength.
#[inline]
fn graded_plateau(v: f64, p: GradedParams) -> f64 {
    if p.plateau_mv <= 0.0 {
        return 0.0;
    }
    let base = logistic((p.v_rest - p.plateau_v_half) / p.plateau_slope);
    p.plateau_mv * (logistic((v - p.plateau_v_half) / p.plateau_slope) - base)
}

/// Graded transmitter release in [0, 1]: a sigmoid of voltage rescaled so
/// that release is exactly zero at rest and one at saturation.
#[inline]
pub(crate) fn graded_release(v: f64, p: GradedParams) -> f64 {
    if !v.is_finite() {
        return 0.0;
    }
    let base = logistic((p.v_rest - p.release_v_half) / p.release_slope);
    let r = (logistic((v - p.release_v_half) / p.release_slope) - base) / (1.0 - base).max(1.0e-12);
    r.clamp(0.0, 1.0)
}

/// Largest graded-membrane sub-step (ms).
pub(crate) const GRADED_MAX_SUBSTEP_MS: f64 = 0.25;

/// Input conductance (relative to the leak) and reversal potential that
/// reproduce `current` at rest: `g (E - V_rest) = R I`.
#[inline]
fn graded_input_conductance(current: f64, p: GradedParams) -> (f64, f64) {
    if current >= 0.0 {
        (p.input_resistance * current / (p.e_exc - p.v_rest), p.e_exc)
    } else {
        (
            p.input_resistance * -current / (p.v_rest - p.e_inh),
            p.e_inh,
        )
    }
}

/// Advance a graded membrane by `dt` ms under constant `current` (mV/ms,
/// the Izhikevich current unit):
///
/// `tau dV/dt = -(V - V_rest) + P(V) + g (E - V)`, with `g (E - V_rest) = R I`
///
/// The input acts as a conductance with reversal `E` (`e_exc` for net
/// depolarising, `e_inh` for net hyperpolarising drive): near rest it is
/// the current `R I`, but the membrane saturates towards `E` instead of
/// growing without bound (a current source reached +85 mV and, through gap
/// junctions, over-drove its spiking partners). Exponential-midpoint
/// sub-steps (<= 0.25 ms): the plateau `P` is taken at the predicted
/// half-step voltage and the remaining linear equation is integrated
/// exactly, so with `P = 0` the result equals the analytic step response for
/// any `dt`.
#[inline]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn graded_transition(old_voltage: f64, current: f64, dt: f64, p: GradedParams) -> f64 {
    graded_transition_syn(old_voltage, current, None, dt, p)
}

/// [`graded_transition`] with the chemical synaptic input of separate
/// synaptic integration as channels: each channel is its own conductance
/// with its own reversal (`e_exc`, `e_inh`, the NMDA reversal), normalised
/// as `g (E - V_rest) = R I_rest` like the net input, so simultaneous
/// excitation and inhibition both act instead of only their net. `current`
/// holds the rest of the input. `syn = None` is [`graded_transition`].
#[inline]
pub(crate) fn graded_transition_syn(
    old_voltage: f64,
    current: f64,
    syn: Option<SynapticChannels>,
    dt: f64,
    p: GradedParams,
) -> f64 {
    let current = sanitize_current(current);
    let mut v = if old_voltage.is_finite() {
        old_voltage
    } else {
        p.v_rest
    };
    if !(dt.is_finite() && dt > 0.0) {
        return v;
    }
    let n = ((dt / GRADED_MAX_SUBSTEP_MS).ceil() as u32).clamp(1, 4096);
    let h = dt / f64::from(n);
    let (g, e) = graded_input_conductance(current, p);
    let (k, ge) = match syn {
        None => (1.0 + g, g * e),
        Some(c) => {
            // Rest-equivalent channel drive -> conductance relative to the
            // leak, `g (E - V_rest) = R I`; the NMDA conductance times R.
            let r = p.input_resistance;
            let (gs, ges) = c.conductance_with(p.v_rest, p.e_exc, p.e_inh, p.inh_weight_reference);
            let (gs, ges) = if gs.is_finite() && ges.is_finite() && gs >= 0.0 {
                (r * gs, r * ges)
            } else {
                (0.0, 0.0)
            };
            (1.0 + g + gs, g * e + ges)
        }
    };
    let decay = libm::exp(-h * k / p.tau_ms);
    let half_decay = libm::exp(-0.5 * h * k / p.tau_ms);
    let target = |v: f64| (p.v_rest + graded_plateau(v, p) + ge) / k;
    for _ in 0..n {
        // Exponential midpoint: the plateau is evaluated at the predicted
        // half-step voltage (second order; exact when the plateau is off).
        let v0 = target(v);
        let mid = v0 + (v - v0) * half_decay;
        let v_inf = target(mid);
        v = v_inf + (v - v_inf) * decay;
    }
    v.clamp(p.v_rest - 120.0, p.v_rest + 150.0)
}

#[cfg(test)]
mod tests {
    use super::{izh_transition, izh_transition_syn, lif_transition};
    use crate::aarnn::dynamics::SynapticChannels;
    use crate::config::{IzhikevichParams, LIFParams};

    #[test]
    fn lif_transition_is_independent_of_iteration_order() {
        let params = LIFParams::default();
        let input = [(0.0, 0, 2.0), (0.5, 2, 2.0), (1.5, 0, -0.25)];
        let serial = input.map(|(v, r, i)| lif_transition(v, r, i, 0.95, params));
        let parallel_style = input
            .iter()
            .rev()
            .map(|&(v, r, i)| lif_transition(v, r, i, 0.95, params))
            .collect::<Vec<_>>();
        assert_eq!(serial[0], parallel_style[2]);
        assert_eq!(serial[1], parallel_style[1]);
        assert_eq!(serial[2], parallel_style[0]);
    }

    /// The inhibitory synaptic input of the net integration with a
    /// reversal: its inhibitory channel (what the runner hands over for a
    /// cell type with `inhibitory_reversal_mv`, a net inhibitory synaptic
    /// drive `-i` as `inh = i`).
    fn net_inhibition(i: f64, rev: Option<f64>) -> (f64, Option<SynapticChannels>) {
        match rev {
            Some(_) if i < 0.0 => (
                0.0,
                Some(SynapticChannels {
                    inh: -i,
                    ..Default::default()
                }),
            ),
            _ => (i, None),
        }
    }

    /// Large one-step inhibitory transients: with current-based inhibition
    /// forward Euler drives the RS cell below the quadratic's lower root and
    /// it rebounds into spikes; with a -75 mV reversal it is
    /// shunted towards -75 mV and stays silent. Mild inhibition is the same
    /// at rest either way (driving-force factor 1).
    #[test]
    fn inhibitory_reversal_stops_rebound_spiking() {
        let run = |rev: Option<f64>| {
            let mut p = IzhikevichParams::from_preset("RS", 1.0);
            p.inh_reversal_mv = rev;
            let (mut v, mut u) = super::izh_resting_state(p);
            let (mut spikes, mut v_min) = (0, f64::MAX);
            for step in 0..1000 {
                // one-step -800 mV/ms transient every 10 ms
                let i = if step % 10 == 0 { -800.0 } else { 0.0 };
                let (i, syn) = net_inhibition(i, rev);
                let t = izh_transition_syn(v, u, i, syn, p, 0.0, false, 0.0, 0.0, 0.0, None, 0);
                spikes += usize::from(t.fired);
                v = t.voltage;
                u = t.recovery;
                v_min = v_min.min(v);
            }
            (spikes, v_min)
        };
        let (legacy_spikes, legacy_min) = run(None);
        let (spikes, v_min) = run(Some(-75.0));
        assert!(
            legacy_spikes > 0 && legacy_min < -83.0,
            "{legacy_spikes} {legacy_min}"
        );
        assert_eq!(spikes, 0);
        assert!(v_min >= -75.0 - 1e-9, "{v_min}");
        // at rest a small inhibitory step is unchanged
        let mut p = IzhikevichParams::from_preset("RS", 1.0);
        let (v0, u0) = super::izh_resting_state(p);
        let a = izh_transition(v0, u0, -1.0, p, 0.0, false, 0.0, 0.0, 0.0, None, 0).voltage;
        p.inh_reversal_mv = Some(-75.0);
        let (i, syn) = net_inhibition(-1.0, p.inh_reversal_mv);
        let b = izh_transition_syn(v0, u0, i, syn, p, 0.0, false, 0.0, 0.0, 0.0, None, 0).voltage;
        let (da, db) = (a - v0, b - v0);
        assert!(
            da < 0.0 && db < 0.0 && (da - db).abs() < 0.2 * da.abs(),
            "{da} {db}"
        );
    }

    /// The reversal belongs to the synapse: a current that is not synaptic
    /// (tonic, electrical, dendritic, the adaptive-threshold offset) stays a
    /// current with the reversal set. Under a tonic -116 mV/ms an RS cell
    /// runs exactly as without the reversal, far below -75 mV (about -97
    /// mV: the stiff membrane at -115 mV makes the 0.5 ms Euler sub-step
    /// oscillate there, as it does without a reversal), not shunted to -75
    /// mV; an adaptive-threshold offset likewise; synaptic inhibition on
    /// top of the tonic current relaxes the cell towards -75 mV
    /// (depolarising it).
    #[test]
    fn inhibitory_reversal_leaves_non_synaptic_current_a_current() {
        let settle = |p: IzhikevichParams, syn: Option<SynapticChannels>, theta: f64| {
            let (mut v, mut u) = super::izh_resting_state(p);
            for _ in 0..2000 {
                let t = izh_transition_syn(
                    v, u, -116.0, syn, p, theta, true, 0.0, -50.0, 50.0, None, 0,
                );
                v = t.voltage;
                u = t.recovery;
            }
            v
        };
        let p = IzhikevichParams::from_preset("RS", 1.0);
        let mut with = p;
        with.inh_reversal_mv = Some(-75.0);
        for theta in [0.0, 4.0] {
            let legacy = settle(p, None, theta);
            let with_reversal = settle(with, None, theta);
            assert_eq!(legacy.to_bits(), with_reversal.to_bits(), "offset {theta}");
            assert!(with_reversal < -90.0, "offset {theta}: {with_reversal}");
        }
        let unshunted = settle(with, None, 0.0);
        // synaptic inhibition still acts through the reversal
        let shunted = settle(
            with,
            Some(SynapticChannels {
                inh: 50.0,
                ..Default::default()
            }),
            0.0,
        );
        assert!(
            shunted > unshunted + 5.0 && shunted < -75.0,
            "{shunted} vs {unshunted}"
        );
    }

    #[test]
    fn izh_transition_handles_adaptive_threshold_and_refractory() {
        let params = IzhikevichParams::from_preset("RS", 1.0);
        let first = izh_transition(
            -65.0,
            -13.0,
            1_000.0,
            params,
            0.0,
            true,
            2.0,
            0.0,
            10.0,
            Some(0),
            3,
        );
        assert!(first.voltage.is_finite());
        assert!(first.recovery.is_finite());
        assert!(first.threshold_offset.is_finite());
        if first.fired {
            assert_eq!(first.refractory, 3);
            assert_eq!(first.threshold_offset, 2.0);
        }

        let blocked = izh_transition(
            -65.0,
            -13.0,
            1_000.0,
            params,
            2.0,
            true,
            2.0,
            0.0,
            10.0,
            Some(2),
            3,
        );
        assert!(!blocked.fired);
        assert_eq!(blocked.refractory, 1);
    }

    /// Reference: the same Izhikevich equations integrated at 0.01 ms.
    fn reference_rate(current: f64, ms: f64) -> f64 {
        let p = IzhikevichParams::from_preset("RS", 0.01);
        let (mut v, mut u) = super::izh_resting_state(p);
        let mut spikes = 0;
        for _ in 0..(ms / 0.01) as usize {
            v += 0.01 * (0.04 * v * v + 5.0 * v + 140.0 - u + current);
            u += 0.01 * (p.recovery_time_constant_a * (p.recovery_sensitivity_b * v - u));
            if v >= p.v_th {
                v = p.membrane_reset_potential_c;
                u += p.recovery_increment_d;
                spikes += 1;
            }
        }
        spikes as f64 / (ms / 1000.0)
    }

    fn kernel_rate(current: f64, ms: f64, dt: f64, adaptive: bool) -> f64 {
        let p = IzhikevichParams::from_preset("RS", dt);
        let (mut v, mut u) = super::izh_resting_state(p);
        let mut theta = 0.0;
        let mut spikes = 0;
        for _ in 0..(ms / dt) as usize {
            let t = izh_transition(v, u, current, p, theta, adaptive, 0.5, -2.0, 5.0, None, 0);
            v = t.voltage;
            u = t.recovery;
            theta = t.threshold_offset
                * if adaptive {
                    (-dt / 200.0_f64).exp()
                } else {
                    1.0
                };
            spikes += usize::from(t.fired);
        }
        spikes as f64 / (ms / 1000.0)
    }

    #[test]
    fn izh_resting_state_is_the_stable_fixed_point() {
        let p = IzhikevichParams::from_preset("RS", 1.0);
        let (v, u) = super::izh_resting_state(p);
        assert!(
            (v + 70.0).abs() < 1e-9 && (u + 14.0).abs() < 1e-9,
            "{v} {u}"
        );
        let mut s = (v, u);
        for _ in 0..2000 {
            let t = izh_transition(s.0, s.1, 0.0, p, 0.0, false, 0.0, 0.0, 0.0, None, 0);
            assert!(!t.fired);
            s = (t.voltage, t.recovery);
        }
        assert!((s.0 - v).abs() < 1e-6);
    }

    /// Sub-stepping keeps the 1 ms transition close to a 0.01 ms reference;
    /// a single 1 ms Euler step overshoots the quadratic upstroke.
    #[test]
    fn izh_substeps_track_fine_reference_firing_rate() {
        for current in [6.0, 10.0, 20.0] {
            let reference = reference_rate(current, 2000.0);
            let kernel = kernel_rate(current, 2000.0, 1.0, false);
            assert!(reference > 1.0);
            assert!(
                ((kernel - reference) / reference).abs() < 0.2,
                "I={current}: kernel {kernel} Hz vs reference {reference} Hz"
            );
        }
    }

    /// The adaptive threshold must lower a sustained firing rate.
    #[test]
    fn adaptive_threshold_reduces_sustained_rate() {
        let plain = kernel_rate(10.0, 3000.0, 1.0, false);
        let adapted = kernel_rate(10.0, 3000.0, 1.0, true);
        assert!(
            adapted < 0.9 * plain,
            "adaptive {adapted} Hz vs plain {plain} Hz"
        );
    }

    fn graded(plateau: f64) -> super::GradedParams {
        let mut bio = crate::config::AarnnBioParams::default();
        bio.graded_enabled = true;
        bio.graded_plateau_mv = plateau;
        super::GradedParams::from_bio(&bio).unwrap()
    }

    /// Fine reference: classical RK4 at 0.001 ms of the same equation.
    fn graded_reference(
        v0: f64,
        current: &dyn Fn(f64) -> f64,
        ms: f64,
        p: super::GradedParams,
    ) -> Vec<f64> {
        let h = 0.001;
        let f = |v: f64, i: f64| {
            let (g, e) = super::graded_input_conductance(i, p);
            (-(v - p.v_rest) + super::graded_plateau(v, p) + g * (e - v)) / p.tau_ms
        };
        let mut v = v0;
        let mut out = Vec::new();
        let per_ms = (1.0 / h) as usize;
        for step in 0..(ms as usize) {
            let i = current(step as f64);
            for _ in 0..per_ms {
                let k1 = f(v, i);
                let k2 = f(v + 0.5 * h * k1, i);
                let k3 = f(v + 0.5 * h * k2, i);
                let k4 = f(v + h * k3, i);
                v += h / 6.0 * (k1 + 2.0 * k2 + 2.0 * k3 + k4);
            }
            out.push(v);
        }
        out
    }

    #[test]
    fn graded_membrane_rests_silently_and_matches_the_analytic_step_response() {
        let p = graded(0.0);
        assert!(super::GradedParams::from_bio(&crate::config::AarnnBioParams::default()).is_none());
        let mut v = p.v_rest;
        for _ in 0..10_000 {
            v = super::graded_transition(v, 0.0, 1.0, p);
        }
        assert_eq!(v, p.v_rest);
        assert_eq!(super::graded_release(v, p), 0.0);
        // Without a plateau the membrane is linear for constant input:
        // V(t) = V_inf + (V_rest - V_inf) exp(-(1 + g) t / tau) with
        // g = R I / (E - V_rest) and V_inf = (V_rest + g E) / (1 + g); any dt.
        for (current, e) in [(3.0_f64, p.e_exc), (-3.0, p.e_inh)] {
            let g = p.input_resistance * current.abs() / (e - p.v_rest).abs();
            let v_inf = (p.v_rest + g * e) / (1.0 + g);
            for dt in [0.1, 1.0, 2.0] {
                let mut v = p.v_rest;
                for k in 1..=200 {
                    v = super::graded_transition(v, current, dt, p);
                    let t = k as f64 * dt;
                    let exact = v_inf + (p.v_rest - v_inf) * libm::exp(-(1.0 + g) * t / p.tau_ms);
                    assert!(
                        (v - exact).abs() < 1e-9,
                        "I {current} dt {dt} t {t}: {v} vs {exact}"
                    );
                }
            }
        }
        // Small inputs are the current R I; large ones saturate at the
        // reversal potentials instead of running away.
        let settle =
            |i: f64| (0..2000).fold(p.v_rest, |v, _| super::graded_transition(v, i, 1.0, p));
        let small = settle(0.01) - p.v_rest;
        assert!(
            (small / (p.input_resistance * 0.01) - 1.0).abs() < 1e-3,
            "{small}"
        );
        assert!(settle(1.0e4) < p.e_exc && settle(1.0e4) > p.e_exc - 0.1);
        assert!(settle(-1.0e4) > p.e_inh && settle(-1.0e4) < p.e_inh + 0.1);
        // Release: zero at rest, 0.5 near the half voltage, saturating, monotone.
        let mut last = -1.0;
        for k in 0..400 {
            let v = -100.0 + 0.25 * k as f64;
            let r = super::graded_release(v, p);
            assert!((0.0..=1.0).contains(&r) && r >= last);
            last = r;
        }
        assert!((super::graded_release(p.release_v_half, p) - 0.5).abs() < 0.02);
        assert!(super::graded_release(0.0, p) > 0.99);
        assert_eq!(super::graded_release(f64::NAN, p), 0.0);
        assert_eq!(
            super::graded_transition(f64::NAN, f64::INFINITY, 1.0, p),
            p.v_rest
        );
    }

    /// A plateau above 4 x slope gives hysteresis: a brief depolarising
    /// pulse latches the cell up, a hyperpolarising pulse resets it. Below
    /// that bound the same pulse decays. The 1 ms kernel tracks a 0.001 ms
    /// RK4 reference throughout.
    #[test]
    fn graded_plateau_is_bistable_and_tracks_a_fine_reference() {
        let pulse = |t: f64| {
            if (100.0..150.0).contains(&t) {
                3.0
            } else if (600.0..650.0).contains(&t) {
                -6.0
            } else {
                0.0
            }
        };
        for (plateau, bistable) in [(30.0, true), (10.0, false)] {
            let p = graded(plateau);
            assert_eq!(p.is_bistable(), bistable);
            let reference = graded_reference(p.v_rest, &pulse, 1000.0, p);
            let mut v = p.v_rest;
            let mut worst: f64 = 0.0;
            let mut trace = Vec::new();
            for (step, r) in reference.iter().enumerate() {
                v = super::graded_transition(v, pulse(step as f64), 1.0, p);
                worst = worst.max((v - r).abs());
                trace.push(v);
            }
            assert!(worst < 0.25, "plateau {plateau}: max error {worst} mV");
            let held = trace[550];
            let after_reset = trace[999];
            if bistable {
                assert!(held > p.plateau_v_half, "latched up: {held}");
                assert!(super::graded_release(held, p) > 0.3);
            } else {
                assert!(held - p.v_rest < 1.0, "monostable decays: {held}");
            }
            assert!(after_reset - p.v_rest < 1.0, "reset: {after_reset}");
        }
    }

    /// The Mg2+ block sees the potential a step starts from, and the
    /// membrane holds the resulting current for the whole step. A step that
    /// starts on a spike upstroke (between the NMDA reversal potential, 0 mV,
    /// and the +30 mV peak, where the 0.5 ms Euler sub-steps often leave a
    /// driven cell) would carry the block's outward current. With the large
    /// NMDA states of layers driven near saturation (about 100, more at
    /// peaks) and a recovery variable from bursting, that current aborted
    /// the spike and drove the membrane through the reversal potential to
    /// the integrator's floor within the step (the probe saw upstroke steps
    /// end at -185 mV).
    /// The filter's [`MgBlock::step_gate`] carries no outward current there,
    /// so the cell crosses the peak and is reset (fired, or reset by a
    /// refractory-blocked crossing). Every preset the profiles use. Found by
    /// the NMDA Mg-block retune QA (amendment 2,
    /// `docs/qa/nmda-mg-block-retune.md`).
    #[test]
    fn spike_upstroke_crosses_with_the_step_gate() {
        use crate::aarnn::dynamics::MgBlock;
        let block = MgBlock::JAHR_STEVENS;
        let (mut aborted, mut past_floor) = (0, 0);
        for preset in ["RS", "FS", "IB", "CH", "LTS"] {
            let p = IzhikevichParams::from_preset(preset, 1.0);
            for u0 in [p.recovery_sensitivity_b * -65.0, 60.0, 120.0] {
                for nmda_state in [20.0, 100.0, 250.0] {
                    for v0 in [0.0, 2.0, 5.0, 10.0, 15.0, 20.0, 25.0, 29.0] {
                        // The block's own current there is outward.
                        let held = nmda_state * block.conductance_gate(v0);
                        assert!(held <= 0.0);
                        let t =
                            izh_transition(v0, u0, held, p, 0.0, false, 0.0, 0.0, 0.0, Some(0), 2);
                        if !t.fired {
                            aborted += 1;
                            // Through the reversal potential, to the floor.
                            if t.voltage <= p.membrane_reset_potential_c - 85.0 {
                                past_floor += 1;
                            }
                        }
                        let current = nmda_state * block.step_gate(v0);
                        assert_eq!(current, 0.0);
                        for refractory in [Some(0), Some(2)] {
                            let t = izh_transition(
                                v0, u0, current, p, 0.0, false, 0.0, 0.0, 0.0, refractory, 2,
                            );
                            assert_eq!(
                                t.voltage, p.membrane_reset_potential_c,
                                "{preset} v0={v0} u0={u0} state={nmda_state} {refractory:?}"
                            );
                            assert_eq!(t.fired, refractory == Some(0));
                        }
                    }
                }
            }
        }
        // Held over the step, the upstroke's outward current aborts spikes and
        // carries the membrane far past the reversal potential.
        assert!(aborted > 0 && past_floor > 0, "{aborted} {past_floor}");
    }

    /// Separate synaptic integration in the Izhikevich kernel.
    mod separate_channels {
        use super::super::{
            GradedParams, conductance_substep, graded_transition, graded_transition_syn,
            izh_resting_state, izh_synaptic_conductance, izh_synaptic_reference_mv, izh_transition,
            izh_transition_syn,
        };
        use crate::aarnn::dynamics::{DEFAULT_INHIBITORY_REVERSAL_MV, SynapticChannels};
        use crate::config::{AarnnBioParams, IzhikevichParams};

        fn inh(x: f64) -> Option<SynapticChannels> {
            Some(SynapticChannels {
                inh: x,
                ..Default::default()
            })
        }

        /// Conductances are referred to the cell type's intrinsic rest: RS
        /// -70 mV, LTS and TC about -64.4 mV, RZ -62.5 mV; the pacemaker
        /// `P` (no resting state) to its saddle-node potential, -50 mV, and
        /// that reference is continuous across the bifurcation where the
        /// resting state disappears.
        #[test]
        fn conductances_are_referred_to_the_intrinsic_rest() {
            let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
            for name in ["RS", "FS", "IB", "CH", "LTS", "RZ", "TC"] {
                let p = IzhikevichParams::from_preset(name, 1.0);
                assert!(close(izh_synaptic_reference_mv(p), izh_resting_state(p).0));
            }
            let rs = IzhikevichParams::from_preset("RS", 1.0);
            assert!(close(izh_synaptic_reference_mv(rs), -70.0));
            let pacemaker = IzhikevichParams::from_preset("P", 1.0);
            assert!(close(izh_synaptic_reference_mv(pacemaker), -50.0));
            // b at the saddle-node bifurcation: 5 - sqrt(4 * 0.04 * 140)
            let b_crit = 5.0 - (4.0f64 * 0.04 * 140.0).sqrt();
            let at = |b: f64| {
                let mut p = rs;
                p.recovery_sensitivity_b = b;
                izh_synaptic_reference_mv(p)
            };
            assert!((at(b_crit - 1e-9) - at(b_crit + 1e-9)).abs() < 1e-2);
            assert!((at(b_crit + 1e-3) - (-(5.0 - b_crit - 1e-3) / 0.08)).abs() < 1e-9);
            for (p, rest) in [(rs, -70.0), (pacemaker, -50.0)] {
                let c = SynapticChannels {
                    exc: 5.0,
                    inh: 2.0,
                    ..Default::default()
                };
                let (g, ge) = izh_synaptic_conductance(c, p);
                assert!(close(ge - g * rest, 3.0), "{}", ge - g * rest);
            }
        }

        /// The inhibitory conductance of a synapse does not depend on the
        /// cell's tonic current. An RS cell resting under a tonic current
        /// of 0, -20 or -116 mV/ms (as the shipped Webots configurations
        /// and the shard fixture's `Inhibited` type set) receives one
        /// GABA-A drive of 3 mV/ms; the conductance the transition applies,
        /// measured from one semi-implicit sub-step, is the same 3 / 5 per
        /// ms in every case (5 mV: E_inh -75 below the -70 mV rest). Referred
        /// to the rest under the tonic current instead (-84.5 and -114.8 mV,
        /// below E_inh, so the reversal was moved to 1 mV below it) it was
        /// 3 / 1: inhibition five times too strong.
        #[test]
        fn inhibitory_gain_is_independent_of_tonic_current() {
            // the default inhibitory reversal, -75 mV
            let p = IzhikevichParams::from_preset("RS", 0.5);
            let e_inh = DEFAULT_INHIBITORY_REVERSAL_MV;
            let drive = 3.0;
            let h = p.dt;
            let k = 5.0 - p.recovery_sensitivity_b;
            for tonic in [0.0, -20.0, -116.0] {
                // the rest the cell holds under its tonic current
                let disc = k * k - 4.0 * 0.04 * (140.0 + tonic);
                let v0 = (-k - disc.sqrt()) / (2.0 * 0.04);
                let u0 = p.recovery_sensitivity_b * v0;
                let free = step(v0, u0, tonic, None, p).0;
                let held = step(v0, u0, tonic, inh(drive), p).0;
                // held = (free + h g E) / (1 + h g)
                let g = (free - held) / (h * (held - e_inh));
                assert!(
                    (g - drive / 5.0).abs() < 1e-9,
                    "tonic {tonic} (rest {v0:.1} mV): g {g} != {}",
                    drive / 5.0
                );
            }
        }

        fn exc(x: f64) -> Option<SynapticChannels> {
            Some(SynapticChannels {
                exc: x,
                ..Default::default()
            })
        }

        fn step(
            v: f64,
            u: f64,
            i: f64,
            syn: Option<SynapticChannels>,
            p: IzhikevichParams,
        ) -> (f64, f64, bool) {
            let t = izh_transition_syn(v, u, i, syn, p, 0.0, false, 0.0, 0.0, 0.0, None, 0);
            (t.voltage, t.recovery, t.fired)
        }

        /// No channels is the legacy transition bit for bit.
        #[test]
        fn no_channels_is_the_legacy_transition() {
            let p = IzhikevichParams::from_preset("RS", 1.0);
            for &(v, u, i) in &[
                (-70.0, -14.0, 0.0),
                (-60.0, -12.0, 9.0),
                (-40.0, -8.0, -30.0),
                (25.0, 0.0, 200.0),
            ] {
                let a = izh_transition(v, u, i, p, 0.0, false, 0.0, 0.0, 0.0, None, 0);
                let b = izh_transition_syn(v, u, i, None, p, 0.0, false, 0.0, 0.0, 0.0, None, 0);
                assert_eq!(a, b);
            }
        }

        /// With no intrinsic term a sub-step is a convex combination of the
        /// membrane and the conductance-weighted reversal, whatever the
        /// conductance: no channel drives the membrane past its reversal.
        #[test]
        fn conductance_substep_never_passes_the_reversal() {
            let mut rng = fastrand::Rng::with_seed(11);
            for _ in 0..10_000 {
                let v = rng.f64() * 200.0 - 150.0;
                let e = rng.f64() * 100.0 - 90.0;
                let g = 10f64.powf(rng.f64() * 12.0 - 6.0);
                let h = 0.5;
                let next = conductance_substep(v, h, 0.0, g, g * e);
                let (lo, hi) = if v < e { (v, e) } else { (e, v) };
                assert!(next >= lo - 1e-9 && next <= hi + 1e-9, "{v} {e} {g} {next}");
            }
        }

        /// Reversal bounds of a whole cell: under any inhibitory channel the
        /// RS cell never falls below its inhibitory reversal, and under an
        /// enormous excitatory channel alone the conductance term clamps it
        /// at 0 mV, its excitatory reversal.
        #[test]
        fn inhibitory_reversal_bounds_hold_for_any_drive() {
            for e_inh in [-80.0, DEFAULT_INHIBITORY_REVERSAL_MV, -72.0] {
                let mut p = IzhikevichParams::from_preset("RS", 1.0);
                p.inh_reversal_mv = Some(e_inh);
                let (mut v, mut u) = izh_resting_state(p);
                for k in 0..2000 {
                    let drive = 10f64.powi((k % 9) as i32 - 2);
                    let (nv, nu, _) = step(v, u, 0.0, inh(drive), p);
                    assert!(nv >= e_inh - 1e-9, "{e_inh}: {nv} after {drive}");
                    v = nv;
                    u = nu;
                }
            }
            // A conductance cannot overshoot: one huge excitatory step from
            // rest clamps the membrane at the excitatory reversal (0 mV,
            // depolarisation block), short of the spike peak, without a NaN
            // or unstable reset.
            let p = IzhikevichParams::from_preset("RS", 1.0);
            let (v, u) = izh_resting_state(p);
            let t =
                izh_transition_syn(v, u, 0.0, exc(1.0e6), p, 0.0, false, 0.0, 0.0, 0.0, None, 0);
            assert!(!t.unstable && t.voltage.is_finite(), "{t:?}");
            assert!(t.voltage > -1.0 && t.voltage < 1.0, "{}", t.voltage);
        }

        /// Large inhibitory transients cause no rebound: one-step -800 mV/ms
        /// GABA drive every 10 ms. Current-based, forward Euler carries the
        /// membrane below the quadratic's lower root and it rebounds into
        /// spikes; as a separate inhibitory channel it relaxes towards the
        /// reversal and stays silent, also while excitation arrives at the
        /// same time (which, netted, would have been cancelled instead).
        #[test]
        fn large_inhibitory_transients_cause_no_rebound() {
            let p = IzhikevichParams::from_preset("RS", 1.0);
            let run = |separate: bool, with_exc: f64| {
                let (mut v, mut u) = izh_resting_state(p);
                let (mut spikes, mut v_min) = (0, f64::MAX);
                for k in 0..1000 {
                    let pulse = k % 10 == 0;
                    let (i, syn) = match (separate, pulse) {
                        (false, true) => (-800.0 + with_exc, None),
                        (false, false) => (0.0, None),
                        (true, true) => (
                            0.0,
                            Some(SynapticChannels {
                                exc: with_exc,
                                inh: 800.0,
                                ..Default::default()
                            }),
                        ),
                        (true, false) => (0.0, None),
                    };
                    let (nv, nu, fired) = step(v, u, i, syn, p);
                    spikes += usize::from(fired);
                    v_min = v_min.min(nv);
                    v = nv;
                    u = nu;
                }
                (spikes, v_min)
            };
            let (legacy_spikes, legacy_min) = run(false, 0.0);
            assert!(
                legacy_spikes > 0 && legacy_min < -83.0,
                "{legacy_spikes} {legacy_min}"
            );
            for with_exc in [0.0, 100.0, 400.0] {
                let (spikes, v_min) = run(true, with_exc);
                assert_eq!(spikes, 0, "exc {with_exc}");
                assert!(v_min >= DEFAULT_INHIBITORY_REVERSAL_MV - 1e-9, "{v_min}");
            }
        }

        /// Shunting: inhibition at rest-equivalent drive equal to the
        /// excitation cancels it at rest in the net form (no input at all);
        /// as separate channels it still holds a depolarised membrane back,
        /// faster than the leak alone, while excitation alone drives it up.
        #[test]
        fn graded_channels_shunt_and_keep_both_inputs() {
            let mut bio = AarnnBioParams::default();
            bio.graded_enabled = true;
            let p = GradedParams::from_bio(&bio).unwrap();
            let v0 = p.v_rest + 15.0;
            let leak_only = graded_transition(v0, 0.0, 1.0, p);
            let balanced = SynapticChannels {
                exc: 4.0,
                inh: 4.0,
                ..Default::default()
            };
            let shunted = graded_transition_syn(v0, 0.0, Some(balanced), 1.0, p);
            assert!(shunted < leak_only, "{shunted} {leak_only}");
            assert!(shunted > p.e_inh);
            // at rest the balanced channels hold the membrane at rest
            let at_rest = graded_transition_syn(p.v_rest, 0.0, Some(balanced), 5.0, p);
            assert!((at_rest - p.v_rest).abs() < 1e-9, "{at_rest}");
            // no channels is the legacy graded transition
            assert_eq!(
                graded_transition(v0, 3.0, 1.0, p),
                graded_transition_syn(v0, 3.0, None, 1.0, p)
            );
        }
    }

    /// A measured resting potential (`AarnnBioParams::izh_rest_mv`) shifts
    /// the cell's intrinsic voltage frame; the synaptic reversals stay
    /// absolute.
    mod measured_rest {
        use super::super::{
            izh_frame_shift_mv, izh_resting_root_mv, izh_resting_state, izh_synaptic_reference_mv,
            izh_transition_syn,
        };
        use crate::aarnn::dynamics::{
            DEFAULT_INHIBITORY_REVERSAL_MV, SynapticChannels, izh_params_for,
            izh_resting_threshold_offset, legacy_nmda_input_gate,
        };
        use crate::config::{AarnnBioParams, IzhikevichParams};

        /// A cell type with the fly importer's class offset `x` (its floor,
        /// with the importer's 7 of adaptation range above it) and a
        /// measured rest.
        fn class(x: Option<f64>, rest: Option<f64>) -> AarnnBioParams {
            let mut b = AarnnBioParams::default();
            if let Some(x) = x {
                b.adaptive_threshold_min = x;
                b.adaptive_threshold_max = x + 7.0;
            }
            b.izh_rest_mv = rest;
            b
        }

        fn saddle_mv(p: IzhikevichParams, x: f64) -> f64 {
            let k = 5.0 - p.recovery_sensitivity_b;
            let disc = k * k - 4.0 * 0.04 * (140.0 - x);
            (-k + disc.sqrt()) / (2.0 * 0.04) + izh_frame_shift_mv(p)
        }

        fn step(
            v: f64,
            u: f64,
            current: f64,
            syn: Option<SynapticChannels>,
            p: IzhikevichParams,
            b: &AarnnBioParams,
        ) -> super::super::IzhTransition {
            izh_transition_syn(
                v,
                u,
                current,
                syn,
                p,
                izh_resting_threshold_offset(b),
                true,
                b.adaptive_threshold_increment,
                b.adaptive_threshold_min,
                b.adaptive_threshold_max,
                Some(0),
                4,
            )
        }

        /// The fly tibia flexor classes (Azevedo et al. 2020, Fig 3C) with
        /// the importer's offsets: each rests at its measured potential, is
        /// referred to it, and its saddle lands at -28 mV, the same for all
        /// three (the equal threshold the offsets assume); unstimulated, it
        /// stays at rest.
        #[test]
        fn fly_flexor_classes_rest_at_their_measured_potential_with_one_saddle() {
            for (x, rest, shift) in [
                (Some(12.0), -68.0, 12.0),
                (Some(6.24), -60.0, 16.0),
                (None, -48.0, 22.0),
            ] {
                let b = class(x, Some(rest));
                let x0 = izh_resting_threshold_offset(&b);
                assert_eq!(x0, x.unwrap_or(0.0));
                let p = izh_params_for(&b, 0.5);
                assert!(
                    (izh_frame_shift_mv(p) - shift).abs() < 1e-9,
                    "{x:?} {}",
                    p.v_shift_mv
                );
                assert_eq!(p.rest_mv, Some(rest));
                let (v0, u0) = izh_resting_state(p);
                assert_eq!(v0, rest);
                assert_eq!(izh_synaptic_reference_mv(p), rest);
                assert!(
                    (saddle_mv(p, x0) + 28.0).abs() < 1e-9,
                    "{x:?} {}",
                    saddle_mv(p, x0)
                );
                let (mut v, mut u) = (v0, u0);
                for _ in 0..4000 {
                    let t = step(v, u, 0.0, None, p, &b);
                    assert!(!t.fired && !t.unstable);
                    (v, u) = (t.voltage, t.recovery);
                }
                assert!((v - rest).abs() < 1e-9, "{x:?} {v}");
            }
        }

        /// The shifted cell is the unshifted one translated by the shift,
        /// with its reversals (excitatory, inhibitory, NMDA) left where they
        /// are in absolute mV: a slow-class cell (offset 0, rest -48, shift
        /// +22) at `v + 22` steps exactly as an RS cell at `v` whose
        /// reversals sit 22 mV lower, through spikes, resets and recovery.
        #[test]
        fn the_shift_translates_the_frame_and_keeps_the_reversals_absolute() {
            let shift = 22.0;
            let mut bs = class(None, Some(-70.0 + shift));
            bs.excitatory_reversal_mv = Some(0.0);
            bs.inhibitory_reversal_mv = Some(DEFAULT_INHIBITORY_REVERSAL_MV);
            let ps = izh_params_for(&bs, 0.5);
            assert!((izh_frame_shift_mv(ps) - shift).abs() < 1e-12);
            let mut bu = class(None, None);
            bu.excitatory_reversal_mv = Some(0.0 - shift);
            bu.inhibitory_reversal_mv = Some(DEFAULT_INHIBITORY_REVERSAL_MV - shift);
            let pu = izh_params_for(&bu, 0.5);
            assert_eq!(izh_frame_shift_mv(pu), 0.0);
            assert!(
                (izh_synaptic_reference_mv(ps) - shift - izh_synaptic_reference_mv(pu)).abs()
                    < 1e-9
            );
            let mut checked = 0;
            for v in [-95.0, -80.0, -70.0, -62.0, -55.0, -45.0, -20.0, 10.0, 29.0] {
                for u in [-20.0, -14.0, -8.0, 0.0, 6.0] {
                    for current in [-5.0, 0.0, 3.0, 12.0] {
                        for (exc, inh, g_nmda) in [
                            (0.0, 0.0, 0.0),
                            (4.0, 0.0, 0.0),
                            (0.0, 3.0, 0.0),
                            (2.0, 1.5, 0.05),
                        ] {
                            let ch = |e_nmda: f64| {
                                Some(SynapticChannels {
                                    exc,
                                    g_nmda,
                                    e_nmda,
                                    inh,
                                })
                            };
                            let a = step(v + shift, u, current, ch(0.0), ps, &bs);
                            let b = step(v, u, current, ch(0.0 - shift), pu, &bu);
                            assert!(
                                (a.voltage - shift - b.voltage).abs() < 1e-9,
                                "v {v} u {u} i {current}: {} vs {}",
                                a.voltage - shift,
                                b.voltage
                            );
                            assert!((a.recovery - b.recovery).abs() < 1e-9);
                            assert_eq!((a.fired, a.unstable), (b.fired, b.unstable));
                            checked += usize::from(a.fired);
                        }
                    }
                }
            }
            assert!(checked > 0, "no spike was compared");
        }

        /// Off (the default), nothing is shifted and nothing new is
        /// serialised; a preset or an offset with no resting state gets no
        /// shift (the import refuses it). The legacy NMDA gate reads the
        /// absolute potential: a slow cell held at its measured rest sees
        /// 0.44 of the gate instead of 0.29 at -70 mV.
        #[test]
        fn off_by_default_and_no_shift_without_a_resting_state() {
            let b = AarnnBioParams::default();
            let p = izh_params_for(&b, 0.5);
            assert_eq!(p.v_shift_mv.to_bits(), 0.0f64.to_bits());
            assert_eq!(p.rest_mv, None);
            let json = serde_json::to_string(&b).unwrap();
            assert!(!json.contains("izh_rest_mv"), "{json}");
            let json = serde_json::to_string(&p).unwrap();
            assert!(
                !json.contains("v_shift_mv") && !json.contains("rest_mv"),
                "{json}"
            );
            let mut pacemaker = class(None, Some(-48.0));
            pacemaker.izh_preset = "P".to_string();
            assert_eq!(izh_params_for(&pacemaker, 0.5).rest_mv, None);
            assert!(izh_resting_root_mv(izh_params_for(&b, 0.5), -5.0).is_none());
            // An offset held below -4 (past the saddle-node) leaves no rest.
            let mut past = class(None, Some(-48.0));
            past.adaptive_threshold_min = -6.0;
            past.adaptive_threshold_max = -5.0;
            assert_eq!(izh_resting_threshold_offset(&past), -5.0);
            assert_eq!(izh_params_for(&past, 0.5).rest_mv, None);
            let g = |v| legacy_nmda_input_gate(0.03, v);
            assert!((g(-70.0) - 0.289).abs() < 1e-3 && (g(-48.0) - 0.440).abs() < 1e-3);
        }
    }
}
