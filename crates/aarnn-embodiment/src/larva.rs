// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Platynereis dumerilii 72 hpf larva (`platynereis-larva-v1`): water-column
//! stimuli, transducers and ciliary force generators, shared by every engine
//! adapter and the closed-loop trials.
//!
//! Units. The body is a dynamically similar 1000:1 model: one model metre is
//! one real millimetre, time is not scaled, viscosity is x 1e6 and gravity
//! x 1e3, so the Reynolds number, the inertial/viscous time ratios and the
//! settling-to-swimming speed ratio equal the real larva's. Model speeds in
//! m/s therefore read directly as real mm/s; forces are x 1e12 and torques
//! x 1e15 the real values (scripts/embodiment_platynereis.py).
//!
//! Every stimulus here is an engineering proxy of the laboratory assays
//! (directional light from above or the side, non-directional UV, pressure
//! steps in a vessel, water vibration), not a measured light field.

use serde::Deserialize;

pub const VERSION: &str = "platynereis-larva-v1";
/// Model metres per real millimetre.
pub const MODEL_M_PER_REAL_MM: f64 = 1.0;
/// Hydrostatic pressure per real millimetre of sea-water depth (1 mbar is
/// about 1 cm of water; Bezares-Calderón et al. 2024).
pub const MBAR_PER_REAL_MM: f64 = 0.1;

/// A time window with a value.
#[derive(Debug, Clone, Copy, Deserialize, PartialEq)]
pub struct Pulse {
    pub start_s: f64,
    pub end_s: f64,
    pub value: f64,
}

/// Sum of the values of the pulses active at `t`.
pub fn active(pulses: &[Pulse], t: f64) -> f64 {
    pulses
        .iter()
        .filter(|p| t >= p.start_s && t < p.end_s)
        .map(|p| p.value)
        .sum()
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Light {
    /// Propagation direction in the world frame (from the source), unit.
    pub direction: [f64; 3],
    /// Cyan/green irradiance (normalised to the transducer range).
    pub cyan: f64,
    /// UV-violet irradiance.
    pub uv: f64,
    /// When non-empty, the light is on only inside these windows, scaled by
    /// their values.
    #[serde(default)]
    pub schedule: Vec<Pulse>,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct PressureSense {
    /// Change above the adapted level that starts a response (mbar).
    pub threshold_mbar: f64,
    /// Change at which the response saturates (mbar).
    pub saturation_mbar: f64,
    /// Adaptation time constant (s).
    pub adaptation_tau_s: f64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Generator {
    pub id: String,
    /// Ciliary band (prototroch, paratroch_I, ...).
    pub band: String,
    pub body: String,
    /// Application point in the body frame (model m).
    pub point_m: [f64; 3],
    /// Force at nominal beating in the body frame (model N).
    pub force_n: [f64; 3],
    /// Azimuth about the body x axis (rad, 0 = dorsal +z, pi/2 = left +y).
    pub azimuth_rad: f64,
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Cilia {
    /// Beat factor at full serotonergic drive (release 0).
    pub max_beat: f64,
    /// Release of a ciliated cell at rest (normal beating).
    pub rest_release: f64,
    /// Release at which the cilia are fully arrested.
    pub arrest_release: f64,
    pub generators: Vec<Generator>,
}

/// Habitat of the larva (scene record `larva`).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Habitat {
    pub version: String,
    /// Water surface height (model m).
    pub surface_z_m: f64,
    pub light: Light,
    pub pressure: PressureSense,
    /// Externally applied pressure steps (mbar), as in a pressure vessel.
    #[serde(default)]
    pub pressure_steps: Vec<Pulse>,
    /// Water vibration amplitude (normalised).
    #[serde(default)]
    pub vibration: Vec<Pulse>,
    /// Delay of the cPRC UV depolarisation (first-order, s).
    pub uv_tau_s: f64,
    /// Transducer time constant of the other channels (s).
    pub transducer_tau_s: f64,
    pub cilia: Cilia,
}

/// Light seen at `t`: (propagation direction, cyan, UV).
pub fn light(h: &Habitat, t: f64) -> ([f64; 3], f64, f64) {
    let on = if h.light.schedule.is_empty() {
        1.0
    } else {
        active(&h.light.schedule, t)
    };
    (h.light.direction, h.light.cyan * on, h.light.uv * on)
}

fn rotate(r: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| (0..3).map(|j| r[i][j] * v[j]).sum())
}

/// Pigment-cup eye: irradiance along its axis, `cos^exponent` acceptance.
/// `r` is the body-to-world rotation, `axis` the eye axis in the body frame;
/// `uv_weight` is the eye's relative UV sensitivity.
pub fn eye(
    r: [[f64; 3]; 3],
    axis: [f64; 3],
    exponent: f64,
    uv_weight: f64,
    light: ([f64; 3], f64, f64),
) -> f64 {
    let a = rotate(r, axis);
    let (d, cyan, uv) = light;
    let c = -(a[0] * d[0] + a[1] * d[1] + a[2] * d[2]);
    if c <= 0.0 {
        return 0.0;
    }
    (c.powf(exponent) * (cyan + uv_weight * uv)).clamp(0.0, 1.0)
}

/// Hydrostatic plus applied pressure (mbar) at height `z` (model m).
pub fn pressure_mbar(h: &Habitat, z: f64, t: f64) -> f64 {
    let depth_mm = ((h.surface_z_m - z) / MODEL_M_PER_REAL_MM).max(0.0);
    depth_mm * MBAR_PER_REAL_MM + active(&h.pressure_steps, t)
}

/// Adapting pressure receptor (cPRC barosensation): graded ON response to an
/// increase above the adapted level.
#[derive(Debug, Clone, Default)]
pub struct PressureState {
    adapted: Option<f64>,
}

impl PressureState {
    pub fn reading(&mut self, p_mbar: f64, dt_s: f64, s: &PressureSense) -> f64 {
        let a = self.adapted.get_or_insert(p_mbar);
        let x = p_mbar - *a - s.threshold_mbar;
        *a += (p_mbar - *a) * (dt_s / s.adaptation_tau_s.max(dt_s));
        (x / (s.saturation_mbar - s.threshold_mbar).max(1e-9)).clamp(0.0, 1.0)
    }
}

/// First-order low-pass (transducer kinetics).
#[derive(Debug, Clone, Default)]
pub struct LowPass {
    y: f64,
}

impl LowPass {
    pub fn step(&mut self, x: f64, dt_s: f64, tau_s: f64) -> f64 {
        if tau_s <= dt_s {
            self.y = x;
        } else {
            self.y += (x - self.y) * dt_s / tau_s;
        }
        self.y
    }
}

/// Ciliary beat factor from a ciliated cell's graded release: release at rest
/// is normal beating (1); depolarisation (cholinergic) arrests the cilia at
/// `arrest_release`; hyperpolarisation (serotonergic) speeds them up to
/// `max_beat` at zero release. Piecewise linear and monotone.
pub fn beat_factor(c: &Cilia, release: f64) -> f64 {
    let r = release.max(0.0);
    if r <= c.rest_release {
        1.0 + (c.max_beat - 1.0) * (c.rest_release - r) / c.rest_release.max(1e-9)
    } else {
        (1.0 - (r - c.rest_release) / (c.arrest_release - c.rest_release).max(1e-9)).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cilia() -> Cilia {
        Cilia {
            max_beat: 1.5,
            rest_release: 0.3,
            arrest_release: 0.8,
            generators: vec![],
        }
    }

    #[test]
    fn beat_factor_is_monotone_with_rest_at_one() {
        let c = cilia();
        assert_eq!(beat_factor(&c, 0.3), 1.0);
        assert_eq!(beat_factor(&c, 0.0), 1.5);
        assert_eq!(beat_factor(&c, 0.8), 0.0);
        assert_eq!(beat_factor(&c, 1.0), 0.0);
        let mut last = f64::INFINITY;
        for k in 0..=100 {
            let b = beat_factor(&c, k as f64 / 100.0);
            assert!(b <= last);
            last = b;
        }
    }

    #[test]
    fn eye_sees_only_light_coming_towards_it() {
        let id = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        // Light from above (propagating -z): an upward eye sees it fully.
        let l = ([0., 0., -1.], 0.8, 0.0);
        assert!((eye(id, [0., 0., 1.], 2.0, 0.5, l) - 0.8).abs() < 1e-12);
        assert_eq!(eye(id, [0., 0., -1.], 2.0, 0.5, l), 0.0);
        // A lateral eye tilted 60 degrees from vertical: cos^2 = 0.25.
        let a = [0., (60f64).to_radians().sin(), (60f64).to_radians().cos()];
        assert!((eye(id, a, 2.0, 0.5, l) - 0.2).abs() < 1e-12);
    }

    #[test]
    fn pressure_responds_to_steps_and_adapts() {
        let s = PressureSense {
            threshold_mbar: 10.0,
            saturation_mbar: 110.0,
            adaptation_tau_s: 30.0,
        };
        let mut p = PressureState::default();
        assert_eq!(p.reading(20.0, 0.002, &s), 0.0);
        let on = p.reading(80.0, 0.002, &s);
        assert!((on - 0.5).abs() < 1e-3, "{on}");
        let mut later = on;
        for _ in 0..30_000 {
            later = p.reading(80.0, 0.002, &s);
        }
        assert!(later < 0.05, "{later}");
    }

    #[test]
    fn hydrostatic_pressure_in_mbar() {
        let h: Habitat = serde_json::from_value(serde_json::json!({
            "version": VERSION, "surface_z_m": 40.0,
            "light": {"direction": [0., 0., -1.], "cyan": 0.8, "uv": 0.0},
            "pressure": {"threshold_mbar": 10.0, "saturation_mbar": 110.0, "adaptation_tau_s": 30.0},
            "pressure_steps": [{"start_s": 1.0, "end_s": 2.0, "value": 100.0}],
            "uv_tau_s": 5.0, "transducer_tau_s": 0.02,
            "cilia": {"max_beat": 1.5, "rest_release": 0.3, "arrest_release": 0.8, "generators": []}
        }))
        .unwrap();
        // 20 mm below the surface: 2 mbar; with the step: 102 mbar.
        assert!((pressure_mbar(&h, 20.0, 0.5) - 2.0).abs() < 1e-12);
        assert!((pressure_mbar(&h, 20.0, 1.5) - 102.0).abs() < 1e-12);
    }
}
