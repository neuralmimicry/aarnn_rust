// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Photoreceptor transduction: light at a receptor's aperture -> the value
//! its sensory neuron reports. This runs body-side (adapter or controller):
//! a few multiply-adds per receptor per frame, so the retina, thalamus and
//! cortex compute stays in the network.
//!
//! * Vertebrate cone: hyperpolarises to light. The response follows a
//!   Naka-Rushton function whose semi-saturation tracks a slowly adapting
//!   background (light adaptation, Weber behaviour; Naka & Rushton 1966;
//!   Normann & Perlman 1979), low-passed by the cone's photopic integration
//!   time (~20 ms; Schneeweis & Schnapf 1995). The sensory neuron reports
//!   GLUTAMATE RELEASE, high in darkness. Downstream signs follow biology:
//!   OFF bipolars keep the sign (ionotropic), ON bipolars invert it (mGluR6).
//! * Insect R1-6: depolarises to light with faster adaptation (tau ~0.3 s)
//!   and a short integration time (~8 ms at daylight; Juusola & Hardie 2001).
//!   The neuron reports depolarisation (histamine release, high in light);
//!   R -> L1/L2/L3 is sign-inverting (HisCl1 chloride channels).
//!
//! Values are events per 2 ms frame: [`PulseDensity`] turns them into the
//! 0/1 pulse train the runtime's threshold encoding expects (~250 Hz at the
//! receptor's maximum, like the other designed-circuit sensors).

use serde::{Deserialize, Serialize};

/// Highest receptor event rate as a fraction of one event per frame.
pub const MAX_EVENT_FRACTION: f64 = 0.5;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Adapting {
    pub tau_adapt_s: f64,
    pub tau_s: f64,
    /// Dark floor added to the adapting level (scene luminance units).
    pub dark: f64,
    adapt: f64,
    y: f64,
    primed: bool,
}

impl Adapting {
    pub fn new(tau_adapt_s: f64, tau_s: f64, dark: f64) -> Self {
        Self {
            tau_adapt_s,
            tau_s,
            dark,
            adapt: 0.0,
            y: 0.0,
            primed: false,
        }
    }

    /// Fraction of the response range (0..1) driven by light `lum` >= 0.
    pub fn step(&mut self, lum: f64, dt_s: f64) -> f64 {
        let lum = if lum.is_finite() { lum.max(0.0) } else { 0.0 };
        if !self.primed {
            // Start adapted to the first scene, as an eye opening on it.
            self.adapt = lum;
            self.y = lum / (2.0 * lum + self.dark);
            self.primed = true;
        }
        self.adapt += (lum - self.adapt) * (dt_s / self.tau_adapt_s).min(1.0);
        let h = lum / (lum + self.adapt + self.dark);
        self.y += (h - self.y) * (dt_s / self.tau_s).min(1.0);
        self.y.clamp(0.0, 1.0)
    }
}

/// Vertebrate cone: reports glutamate release (high in the dark).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Cone(pub Adapting);

impl Default for Cone {
    fn default() -> Self {
        Self(Adapting::new(0.5, 0.02, 0.02))
    }
}

impl Cone {
    pub fn step(&mut self, lum: f64, dt_s: f64) -> f64 {
        MAX_EVENT_FRACTION * (1.0 - self.0.step(lum, dt_s))
    }
}

/// Insect photoreceptor (R1-6, R7, R8): reports depolarisation.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InsectPhotoreceptor(pub Adapting);

impl Default for InsectPhotoreceptor {
    fn default() -> Self {
        Self(Adapting::new(0.3, 0.008, 0.02))
    }
}

impl InsectPhotoreceptor {
    pub fn step(&mut self, lum: f64, dt_s: f64) -> f64 {
        MAX_EVENT_FRACTION * self.0.step(lum, dt_s)
    }
}

/// First-order sigma-delta: a value v in [0, 1] -> one event every 1/v frames.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct PulseDensity {
    acc: f64,
}

impl PulseDensity {
    pub fn step(&mut self, v: f64) -> bool {
        self.acc += v.clamp(0.0, 1.0);
        if self.acc >= 1.0 {
            self.acc -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cone_signs_and_adaptation() {
        let mut c = Cone::default();
        let rest = (0..500).map(|_| c.step(0.5, 0.002)).last().unwrap();
        let lit = (0..10).map(|_| c.step(1.0, 0.002)).last().unwrap();
        assert!(
            lit < rest,
            "light must reduce glutamate release: {rest} {lit}"
        );
        // Weber adaptation: after seconds at the brighter level the release
        // returns towards the same operating point.
        let adapted = (0..2500).map(|_| c.step(1.0, 0.002)).last().unwrap();
        assert!((adapted - rest).abs() < 0.02, "{rest} {adapted}");
        let mut c2 = Cone::default();
        (0..500).for_each(|_| {
            c2.step(0.5, 0.002);
        });
        let dark = (0..10).map(|_| c2.step(0.1, 0.002)).last().unwrap();
        assert!(dark > rest);
    }

    #[test]
    fn insect_photoreceptor_depolarises_and_is_fast() {
        let mut r = InsectPhotoreceptor::default();
        let rest = (0..500).map(|_| r.step(0.5, 0.002)).last().unwrap();
        let lit = (0..5).map(|_| r.step(1.0, 0.002)).last().unwrap();
        assert!(lit > rest + 0.05, "{rest} {lit}");
    }

    #[test]
    fn pulse_density_rate() {
        let mut p = PulseDensity::default();
        let n = (0..1000).filter(|_| p.step(0.25)).count();
        assert_eq!(n, 250);
    }
}
