// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Body-side periphery rig: runs the receptor organs a pathway selection
//! needs (mammal brainstem, sonar echo network, noses and antennae, insect
//! ears) and turns their output spikes into the runtime's sensor events, in
//! the fragment's sensor order.
//!
//! The rig is what a controller or adapter runs next to the body. Each
//! frame it takes the microphone PCM, sonar echo envelopes (once per ping),
//! the air at each odour sensor and the body's energy gain; [`Rig::frame`]
//! then writes one event per sensor whose cell spiked. A cell that spiked
//! more than once in a frame (or a sonar cell counting a whole ping) keeps
//! the rest queued for the next frames, so every spike reaches the network.
use std::collections::HashMap;
use std::time::Instant;

use aarnn_embodiment::auditory_brainstem::MammalBrainstem;
use aarnn_embodiment::insect_hearing::{JohnstonsOrgan, TympanalPair};
use aarnn_embodiment::olfaction::Epithelium;
use aarnn_embodiment::sonar_echo::{EchoDelayNet, TympanalUltrasound};
use aarnn_embodiment::spiking::Rng;

use crate::fragment::Fragment;
use crate::framework::{Biomimicry, BodySpec, PathwayKind, Selection};

/// Most spikes a sensor keeps queued (a 2 ms frame carries one).
const MAX_QUEUE: u32 = 8;

#[derive(Debug, Default, Clone, Copy)]
pub struct Costs {
    pub audio_ns: u128,
    pub sonar_ns: u128,
    pub odour_ns: u128,
    pub frames: u64,
    pub pings: u64,
}

enum Sonar {
    Bat(Box<EchoDelayNet>, Vec<Option<usize>>),
    Moth(TympanalUltrasound, Vec<[Option<usize>; 2]>, Rng),
}

pub struct Rig {
    pub labels: Vec<String>,
    index: HashMap<String, usize>,
    brainstem: Option<(MammalBrainstem, Vec<Option<usize>>, Vec<String>)>,
    sonar: Option<Sonar>,
    noses: Vec<(Epithelium, Vec<Option<usize>>)>,
    tympanal: Option<(TympanalPair, Vec<Option<usize>>, [String; 2])>,
    jo: Vec<(JohnstonsOrgan, Vec<Option<usize>>, String, String)>,
    reward: Option<usize>,
    reward_on: bool,
    queue: Vec<u32>,
    pub cost: Costs,
}

impl Rig {
    pub fn new(body: &BodySpec, sel: &Selection, frag: &Fragment) -> Result<Self, String> {
        let labels: Vec<String> = frag.sensors.iter().map(|s| s.label.clone()).collect();
        let index: HashMap<String, usize> = labels
            .iter()
            .enumerate()
            .map(|(i, l)| (l.clone(), i))
            .collect();
        let map = |names: Vec<String>| -> Vec<Option<usize>> {
            names.iter().map(|n| index.get(n).copied()).collect()
        };
        let has = |k: PathwayKind| sel.pathways.contains(&k);
        let mut rig = Rig {
            queue: vec![0; labels.len()],
            reward: index.get(crate::olfaction::REWARD_SENSOR).copied(),
            labels: labels.clone(),
            index: index.clone(),
            brainstem: None,
            sonar: None,
            noses: Vec::new(),
            tympanal: None,
            jo: Vec::new(),
            reward_on: false,
            cost: Costs::default(),
        };
        if has(PathwayKind::Audition) {
            match sel.biomimicry {
                Biomimicry::Primate => {
                    let cfg = crate::audition::primate::brainstem_config(body, sel.depth)?;
                    let mut mics = cfg.ears.to_vec();
                    if let Some(r) = &cfg.rear {
                        mics.extend(r.iter().cloned());
                    }
                    let bs = MammalBrainstem::new(cfg);
                    let m = map(bs.outputs().iter().map(|o| o.label.clone()).collect());
                    rig.brainstem = Some((bs, m, mics));
                }
                Biomimicry::Insect => {
                    match crate::audition::insect::InsectHearing::from_selection(sel) {
                        crate::audition::insect::InsectHearing::Tympanal => {
                            let t = crate::audition::insect::tympanal_pair(body, sel.depth)?;
                            let m = map(t.labels());
                            let mut ty: Vec<_> = body
                                .mics
                                .iter()
                                .filter(|x| x.role == crate::framework::MicRole::Tympanum)
                                .collect();
                            ty.sort_by(|a, b| b.mount_m[1].partial_cmp(&a.mount_m[1]).unwrap());
                            rig.tympanal = Some((t, m, [ty[0].name.clone(), ty[1].name.clone()]));
                        }
                        crate::audition::insect::InsectHearing::JohnstonsOrgan => {
                            for (jo, front, back) in
                                crate::audition::insect::johnstons_organs(body, sel.depth)?
                            {
                                let m = map(jo.labels());
                                rig.jo.push((jo, m, front, back));
                            }
                        }
                    }
                }
            }
        }
        if has(PathwayKind::Olfaction) {
            let devices = body
                .olfactory
                .as_ref()
                .map(|o| o.devices.clone())
                .unwrap_or_default();
            let epis: Vec<Epithelium> = match sel.biomimicry {
                Biomimicry::Primate => vec![crate::olfaction::primate::epithelium(
                    sel.depth,
                    &devices[0],
                )],
                Biomimicry::Insect => crate::olfaction::insect::antennae(sel.depth, &devices),
            };
            for e in epis {
                let m = map(e.labels());
                rig.noses.push((e, m));
            }
        }
        if has(PathwayKind::Echolocation) {
            let head = crate::sonar::head_for(body.sonar.as_deref().unwrap_or(""))
                .ok_or("unknown sonar head")?;
            let moth = sel.biomimicry == Biomimicry::Insect
                && crate::sonar::insect::SonarMode::from_selection(sel)
                    == crate::sonar::insect::SonarMode::TympanalDetect;
            rig.sonar = Some(if moth {
                let m = head
                    .receivers
                    .iter()
                    .map(|r| {
                        [
                            index.get(&format!("{}.tymp_A1.0000", r.0)).copied(),
                            index.get(&format!("{}.tymp_A2.0000", r.0)).copied(),
                        ]
                    })
                    .collect();
                Sonar::Moth(TympanalUltrasound::default(), m, Rng::new(29))
            } else {
                let net = crate::sonar::echo_net(head, sel.depth);
                let m = map(net.outputs().iter().map(|o| o.label.clone()).collect());
                Sonar::Bat(Box::new(net), m)
            });
        }
        Ok(rig)
    }

    pub fn sensor_index(&self, label: &str) -> Option<usize> {
        self.index.get(label).copied()
    }

    /// Microphone names the audition organs read, in the order they want.
    pub fn microphones(&self) -> Vec<String> {
        let mut v = Vec::new();
        if let Some((_, _, m)) = &self.brainstem {
            v.extend(m.iter().cloned());
        }
        if let Some((_, _, m)) = &self.tympanal {
            v.extend(m.iter().cloned());
        }
        for (_, _, f, b) in &self.jo {
            v.push(f.clone());
            v.push(b.clone());
        }
        v
    }

    fn add(queue: &mut [u32], map: &[Option<usize>], counts: &[u32]) {
        for (m, &c) in map.iter().zip(counts) {
            if let Some(i) = m {
                queue[*i] = (queue[*i] + c).min(MAX_QUEUE);
            }
        }
    }

    /// Microphone PCM (Pa) for this frame, keyed by microphone name.
    pub fn audio(&mut self, pcm: &HashMap<String, Vec<f32>>) {
        let t0 = Instant::now();
        if let Some((bs, map, mics)) = &mut self.brainstem {
            let blocks: Vec<&[f32]> = mics
                .iter()
                .map(|m| pcm.get(m).map(Vec::as_slice).unwrap_or(&[]))
                .collect();
            if blocks.iter().all(|b| !b.is_empty()) {
                bs.process(&blocks);
            }
            let (c, _) = bs.take_frame();
            Self::add(&mut self.queue, map, &c);
        }
        if let Some((t, map, mics)) = &mut self.tympanal {
            if let (Some(l), Some(r)) = (pcm.get(&mics[0]), pcm.get(&mics[1])) {
                t.process(l, r);
            }
            let (c, _) = t.take_frame();
            Self::add(&mut self.queue, map, &c);
        }
        for (jo, map, front, back) in &mut self.jo {
            if let (Some(f), Some(b)) = (pcm.get(front), pcm.get(back)) {
                jo.process_pair(f, b);
            }
            let (c, _) = jo.take_frame();
            Self::add(&mut self.queue, map, &c);
        }
        self.cost.audio_ns += t0.elapsed().as_nanos();
    }

    /// Sustained antennal deflection (gravity, wind) for the JO static zones.
    pub fn set_antenna_deflection(&mut self, side: usize, d: f64) {
        if let Some((jo, ..)) = self.jo.get_mut(side) {
            jo.set_static_deflection(d);
        }
    }

    /// One sonar ping: each receiver's echo envelope (Pa) at the sonar
    /// network's sample period (`sonar_dt_s`).
    pub fn ping(&mut self, envelopes: &[Vec<f64>]) {
        let t0 = Instant::now();
        match &mut self.sonar {
            Some(Sonar::Bat(net, map)) => {
                let c = net.ping(envelopes);
                Self::add(&mut self.queue, map, &c);
            }
            Some(Sonar::Moth(det, map, rng)) => {
                for (env, m) in envelopes.iter().zip(map.iter()) {
                    let (a1, a2) = det.counts(env, 50e-6, rng);
                    for (slot, c) in m.iter().zip([a1, a2]) {
                        if let Some(i) = slot {
                            self.queue[*i] = (self.queue[*i] + c).min(MAX_QUEUE);
                        }
                    }
                }
            }
            None => {}
        }
        self.cost.sonar_ns += t0.elapsed().as_nanos();
        self.cost.pings += 1;
    }

    pub fn sonar_dt_s(&self) -> f64 {
        match &self.sonar {
            Some(Sonar::Bat(n, _)) => n.dt_s(),
            _ => 50e-6,
        }
    }

    /// The air (odorant concentrations) at each olfactory device, in the
    /// body's device order, for `dt_s`.
    pub fn odour(&mut self, air: &[Vec<f64>], dt_s: f64) {
        let t0 = Instant::now();
        for ((e, map), a) in self.noses.iter_mut().zip(air) {
            // receptors integrate at 2 ms or finer
            let n = (dt_s / 0.002).ceil().max(1.0) as usize;
            for _ in 0..n {
                e.step(a, dt_s / n as f64);
            }
            let (c, _) = e.take_frame();
            Self::add(&mut self.queue, map, &c);
        }
        self.cost.odour_ns += t0.elapsed().as_nanos();
    }

    /// Network-driven sniff rate (mammal nose).
    pub fn set_sniff_hz(&mut self, hz: f64) {
        for (e, _) in &mut self.noses {
            e.set_sniff_hz(hz);
        }
    }

    /// Glomerular input map (receptor activations) of each olfactory device.
    pub fn glomerular_maps(&self) -> Vec<Vec<f64>> {
        self.noses.iter().map(|(e, _)| e.glomerular_map()).collect()
    }

    pub fn set_reward(&mut self, on: bool) {
        self.reward_on = on;
    }

    /// Writes this frame's events (one per sensor at most) into `out`.
    pub fn frame(&mut self, out: &mut [i8]) {
        for (o, q) in out.iter_mut().zip(self.queue.iter_mut()) {
            if *q > 0 {
                *o = 1;
                *q -= 1;
            } else {
                *o = 0;
            }
        }
        if let (Some(i), true) = (self.reward, self.reward_on)
            && let Some(o) = out.get_mut(i)
        {
            *o = 1;
        }
        self.cost.frames += 1;
    }
}
