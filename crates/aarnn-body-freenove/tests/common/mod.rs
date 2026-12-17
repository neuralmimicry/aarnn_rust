// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Shared test rig: the bridge on the register-level simulated robot with a
//! scripted brain, on a simulated clock.
#![allow(dead_code)]
use aarnn_body_freenove::{
    FRAME_S, JOINTS,
    bridge::{
        BrainLink, Bridge, BridgeOptions, HardwareTiming, InlineHardware, TickReport,
        joint_channels,
    },
    calibration::Calibration,
    contract::embedded_model,
    hal::BoardConfig,
    hardware::map,
    mock::{MockRobot, SimWorld, mock_robot_with},
    safety::{Mode, Request, SafetyConfig, State},
};
use aarnn_embodiment::aer::{Capture, OutputCode, Reply, Status};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

pub type Pattern = Box<dyn FnMut(u64) -> Vec<u32> + Send>;

pub struct BrainState {
    pub ready: bool,
    pub fault: Option<String>,
    /// Stop answering (link loss).
    pub silent: bool,
    pub width: usize,
    pub code: OutputCode,
    pub pattern: Pattern,
    pub pending: VecDeque<Reply>,
    pub exchanges: u64,
}

/// A scripted brain: answers every capture at once with `pattern(step)`.
#[derive(Clone)]
pub struct FakeBrain(pub Arc<Mutex<BrainState>>);
impl FakeBrain {
    pub fn new(code: OutputCode, pattern: Pattern) -> Self {
        Self(Arc::new(Mutex::new(BrainState {
            ready: true,
            fault: None,
            silent: false,
            width: JOINTS,
            code,
            pattern,
            pending: VecDeque::new(),
            exchanges: 0,
        })))
    }
    /// A graded brain holding every joint at the calibration pose (q = 0):
    /// activation 0.5 = one event every other frame.
    pub fn holding() -> Self {
        Self::new(
            OutputCode::PulseDensity,
            Box::new(|step| vec![(step % 2 == 0) as u32; JOINTS]),
        )
    }
}
impl BrainLink for FakeBrain {
    fn submit(&mut self, c: Capture) -> bool {
        let mut s = self.0.lock().unwrap();
        assert_eq!(c.values.len(), 38, "the twin's 38 sensory channels");
        assert!(
            c.values.iter().all(|v| (0. ..=1.).contains(v)),
            "normalised sensors"
        );
        if s.ready && !s.silent && s.fault.is_none() {
            let mut spikes = (s.pattern)(c.step);
            spikes.resize(s.width, 0);
            let code = s.code;
            s.pending.push_back(Reply {
                source_step: c.step,
                timestamp_us: c.timestamp_us,
                spikes,
                output_code: code,
            });
            s.exchanges += 1;
        }
        true
    }
    fn receive(&mut self) -> Option<Reply> {
        self.0.lock().unwrap().pending.pop_front()
    }
    fn status(&self) -> Status {
        let s = self.0.lock().unwrap();
        Status {
            ready: s.ready,
            output_code: s.code,
            exchanges: s.exchanges,
            fault: s.fault.clone(),
            ..Status::default()
        }
    }
}

pub struct Rig {
    pub bridge: Bridge<InlineHardware<MockRobot>>,
    pub world: Arc<Mutex<SimWorld>>,
    pub brain: FakeBrain,
    pub t: f64,
    pub cal: Calibration,
}

pub fn verified_calibration() -> Calibration {
    let model = embedded_model().unwrap();
    let mut cal = Calibration::freenove_default(&model.io.output_names).unwrap();
    cal.verified.directions = true;
    cal.verified.offsets = true;
    cal.verified.limits = true;
    cal.verified.imu_axes = true;
    cal.verified.battery_scale = true;
    cal
}

impl Rig {
    pub fn with(
        brain: FakeBrain,
        cal: Calibration,
        safety: SafetyConfig,
        stand_accepted: bool,
        hw_watchdog_ms: f64,
    ) -> Self {
        Self::with_world(
            SimWorld::new(),
            brain,
            cal,
            safety,
            stand_accepted,
            hw_watchdog_ms,
        )
    }
    /// A rig on a prepared simulated board (a stock server's leftovers, an
    /// odd oscillator).
    pub fn with_world(
        world: SimWorld,
        brain: FakeBrain,
        cal: Calibration,
        safety: SafetyConfig,
        stand_accepted: bool,
        hw_watchdog_ms: f64,
    ) -> Self {
        let opts = BridgeOptions {
            safety,
            stand_accepted,
            ..BridgeOptions::default()
        };
        Self::with_options(world, brain, cal, opts, hw_watchdog_ms)
    }
    /// A rig with every bridge option given.
    pub fn with_options(
        world: SimWorld,
        brain: FakeBrain,
        cal: Calibration,
        opts: BridgeOptions,
        hw_watchdog_ms: f64,
    ) -> Self {
        let model = embedded_model().unwrap();
        let (hal, world) = mock_robot_with(world, BoardConfig::from_calibration(map(), &cal));
        let hw = InlineHardware::new(
            hal,
            joint_channels(&cal),
            HardwareTiming::new(hw_watchdog_ms),
        )
        .unwrap();
        let link: Box<dyn BrainLink> = Box::new(brain.clone());
        let bridge = Bridge::new(model, cal.clone(), hw, Some(link), opts).unwrap();
        Self {
            bridge,
            world,
            brain,
            t: 0.,
            cal,
        }
    }
    pub fn new(brain: FakeBrain) -> Self {
        Self::with(
            brain,
            verified_calibration(),
            SafetyConfig::default(),
            true,
            200.,
        )
    }
    pub fn tick(&mut self) -> TickReport {
        let r = self.bridge.tick(self.t);
        self.t += FRAME_S;
        r
    }
    pub fn run(&mut self, seconds: f64) -> TickReport {
        let n = (seconds / FRAME_S).round().max(1.) as usize;
        let mut last = None;
        for _ in 0..n {
            last = Some(self.tick());
        }
        last.unwrap()
    }
    pub fn request(&mut self, r: Request) -> Result<String, String> {
        self.bridge.request(&r, self.t)
    }
    /// The person at the robot asks for a presence code for `mode`, hears
    /// it (and presses and releases the e-stop button when one is fitted).
    /// Waits out the challenge rate limit.
    pub fn presence_code(&mut self, mode: Mode) -> String {
        let mut tries = 0;
        loop {
            match self.bridge.presence_challenge(mode, self.t) {
                Ok(_) => break,
                Err(e) if e.contains("wait") && tries < 2 => {
                    tries += 1;
                    self.run(aarnn_body_freenove::bridge::PRESENCE_MIN_INTERVAL_S);
                }
                Err(e) => panic!("presence challenge: {e}"),
            }
        }
        let code = self.bridge.presence_code().unwrap().to_string();
        let fitted = self.world.lock().unwrap().button.is_some();
        if fitted {
            self.world.lock().unwrap().button = Some(true);
            self.run(0.05);
            self.world.lock().unwrap().button = Some(false);
            self.run(0.05);
        }
        code
    }
    /// An arm request with the presence code the robot beeped.
    pub fn request_arm(&mut self, mode: Mode) -> Result<String, String> {
        let code = self.presence_code(mode);
        self.bridge.request_present(
            &Request::Arm {
                mode,
                confirm: mode.phrase().into(),
            },
            Some(&code),
            self.t,
        )
    }
    pub fn arm(&mut self, mode: Mode) {
        self.run(0.3);
        self.request_arm(mode).unwrap();
        for _ in 0..5000 {
            self.tick();
            if matches!(self.bridge.state(), State::Armed { .. }) {
                return;
            }
        }
        panic!("never armed: {:?}", self.bridge.state());
    }
    pub fn state(&self) -> State {
        self.bridge.state().clone()
    }
    /// Pulse on every leg channel as the simulated PCA9685s output it.
    pub fn leg_pulses(&self) -> Vec<Option<f64>> {
        let w = self.world.lock().unwrap();
        self.cal
            .joints
            .iter()
            .map(|j| w.pulse_us(j.channel))
            .collect()
    }
    pub fn all_relaxed(&self) -> bool {
        self.leg_pulses().iter().all(Option::is_none)
    }
    pub fn all_driven(&self) -> bool {
        self.leg_pulses().iter().all(Option::is_some)
    }
    pub fn stop_reason(&self) -> Option<String> {
        match self.bridge.state() {
            State::EStopped { reason, .. } => Some(reason.name().to_string()),
            _ => None,
        }
    }
    /// Set the simulated IMU to a body tilted by `roll` and `pitch` (rad) at
    /// rest (sensor axes = body axes in the default calibration).
    pub fn tilt(&self, roll: f64, pitch: f64) {
        let g = aarnn_body_freenove::drivers::mpu6050::G;
        self.world.lock().unwrap().accel_mps2 = [
            -g * pitch.sin(),
            g * roll.sin() * pitch.cos(),
            g * roll.cos() * pitch.cos(),
        ];
    }
}
