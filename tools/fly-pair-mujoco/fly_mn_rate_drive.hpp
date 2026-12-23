// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// MN spikes -> muscle excitation for a closed loop that exchanges spikes every 2 ms.
//
// The fleet decoder (FlySpikeDrive, fly_label_contract.hpp) adapts the AARNN API's sampling
// of tens to hundreds of ms: a 600 ms trace in which three recent spikes give full
// excitation. In a 2 ms loop that adaptation is not needed and it is not the body's
// biology: it gives full excitation at 5 Hz, four times the 20 Hz the wing model takes as
// full power (fly_wings.hpp: hover 5 Hz = 0.25), and its 600 ms smoothing removes any
// rhythm faster than ~0.3 Hz (a 10 Hz stepping or grooming burst reaches the muscle as a
// constant). Here every spike reaches its muscle at once and the muscle's own activation
// dynamics (fly_muscles.hpp, fly_wings.hpp) do the smoothing.
//
// Each output keeps a leaky spike trace whose time constant is the inverse of the firing
// rate that gives full excitation for its muscle, capped at 1: the mean excitation is the
// MN's firing rate over that rate, and one spike is one twitch-sized pulse.
//   - indirect flight power muscles (DLM, DVM): 20 Hz (fly_wings.hpp's own scale);
//   - wing steering and tension muscles: one spike per wingbeat at hover gives their hover
//     activation (tonic classes 0.5), so full excitation is two spikes per hover wingbeat
//     (2 x 218 Hz, the male's beat scaled by his length ratio);
//   - leg, proboscis and other muscles: 100 Hz on this decoder's clock, the brain's (model)
//     time, so the trace's tau is 10 ms model (3.5 ms real). With the muscle's activation
//     kinetics (fly_muscles.hpp) that reproduces Azevedo et al. 2020's measured tibia-flexor
//     twitches (eLife 9:e56754, PMID 32490810, doi:10.7554/eLife.56754: about 10 / 1 / <0.1 uN
//     per spike for fast / intermediate / slow units, two spikes about 1.6x one): the body-model
//     check fti_cal gives 12.2 / 1.07 / 0.009 uN and 1.65x (r18 audit, LOCAL_CHANGES.md). The
//     100 Hz is not a real-time fusion rate (no Drosophila force-frequency curve was found): in
//     real Hz, a regular train gives about 0.56 activation at 100 Hz and 0.98 at 200 Hz, so the
//     twitches fuse at about 130-200 Hz real (the 7.6 ms real hold before relaxation). A 100 Hz
//     REAL scale (35.4 Hz here) doubles the single twitch (23.1 uN fast) and was not adopted.

#include <algorithm>
#include <cmath>
#include <vector>

#include "fly_body.hpp"
#include "fly_wings.hpp"

namespace nm_webots::fly {

class MnRateDrive {
 public:
  void configure(const FlyMotorMap &map, bool male) {
    const double beat = hover_kinematics(male).frequency_hz;
    full_hz_.assign(map.outputs.size(), 100.0);
    for (std::size_t o = 0; o < map.outputs.size(); ++o) {
      const auto &spec = map.outputs[o];
      if (spec.effector == Effector::wing && spec.flight_class >= 0) {
        const auto &cls = kFlightMuscles[static_cast<std::size_t>(spec.flight_class)];
        full_hz_[o] = cls.group == FlightGroup::power ? 20.0 : 2.0 * beat;
      }
    }
    value_.assign(full_hz_.size(), 0.0);
    stamp_.assign(full_hz_.size(), 0.0);
  }

  std::size_t size() const { return full_hz_.size(); }
  double full_rate_hz(std::size_t output) const { return full_hz_[output]; }

  void spike(std::size_t output, double now_ms) {
    if (output >= value_.size())
      return;
    value_[output] = std::min(1.0, trace(output, now_ms) + 1.0);
    stamp_[output] = now_ms;
  }

  double trace(std::size_t output, double now_ms) const {
    if (output >= value_.size() || value_[output] <= 0.0)
      return 0.0;
    const double tau_ms = 1000.0 / full_hz_[output];
    return value_[output] * std::exp(-std::max(0.0, now_ms - stamp_[output]) / tau_ms);
  }

  void excitation(double now_ms, std::vector<double> &out) const {
    out.resize(value_.size());
    for (std::size_t i = 0; i < value_.size(); ++i)
      out[i] = std::clamp(trace(i, now_ms), 0.0, 1.0);
  }

 private:
  std::vector<double> full_hz_, value_, stamp_;
};

}  // namespace nm_webots::fly
