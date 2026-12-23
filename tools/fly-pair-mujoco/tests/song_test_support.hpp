// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Shared helpers of the hearing tests (song_field_tests.cpp, wing_song_tests.cpp): checks,
// a fly hovering at its set point, spike rates of the senses, and a receiver's two aristae
// listening to wing sources. Standalone: no MuJoCo.

#include <array>
#include <cmath>
#include <cstdio>
#include <string>
#include <vector>

#include "fly_song_field.hpp"

namespace song_test {

using namespace nm_webots::fly;

inline int failures = 0;
inline void check(bool ok, const char *what) {
  if (!ok) {
    ++failures;
    std::printf("FAIL: %s\n", what);
  }
}
inline bool near(double a, double b, double rel) { return std::abs(a - b) <= rel * std::abs(b); }

inline constexpr double kFemaleLengthMm = 2.5;  // body length, the "BL" of the tables
inline constexpr double kDtModelMs = 2.0;       // the world's 2 ms frame

// A fly hovering at the hover set point of its sex (no network: the class activations and
// the power at their hover values, both wings open).
inline FlyWingMuscles hovering(bool male, double power = -1.0) {
  FlyWingMuscles w;
  w.set_sex(male);
  for (std::size_t c = 0; c < kFlightMuscles.size(); ++c)
    if (kFlightMuscles[c].group != FlightGroup::power)
      for (bool right : {false, true})
        w.set_activation(right, static_cast<int>(c), kFlightMuscles[c].hover_activation);
  w.set_power(power < 0.0 ? w.hover().power_excitation : power);
  w.set_extension(false, true);  // both wings open (engaged with the beating thorax)
  w.set_extension(true, true);
  return w;
}

// Spike rates (Hz) of each channel over `seconds` of real time at a constant input. After a
// configure() the first update primes every adaptation state at its steady state for
// `prime`; later calls continue from the current state.
inline std::vector<double> rates(FlySenses &s, const FlySenseInput &prime, const FlySenseInput &in,
                                 double seconds) {
  s.update(prime);
  const auto c0 = s.counts();
  const long steps = std::lround(seconds / real_seconds(kDtModelMs));
  for (long k = 0; k < steps; ++k)
    s.update(in);
  const auto c1 = s.counts();
  std::vector<double> r(c0.size());
  for (std::size_t i = 0; i < r.size(); ++i)
    r[i] = static_cast<double>(c1[i] - c0[i]) / (steps * real_seconds(kDtModelMs));
  return r;
}

using Carriers = std::array<double, kSoundCarriers>;
struct Heard {
  std::array<Carriers, 2> mm_s{}, hz{};
};
// What a receiver whose head sits at `head` (real mm), level and facing the emitter's
// root, hears at its two aristae (the world's hearing() with a yaw-only head frame).
template <std::size_t N>
Heard listen(const std::array<WingSound, N> &src, const Vec3 &head, bool receiver_male) {
  const double yaw = std::atan2(-head[1], -head[0]);
  const double c = std::cos(yaw), s = std::sin(yaw);
  const double rh[9] = {c, -s, 0, s, c, 0, 0, 0, 1};
  const double lr = sense_body(receiver_male).length_ratio;
  Heard h;
  for (int side = 0; side < 2; ++side) {
    const double local[3] = {0.48 * lr, (side == 0 ? 0.09 : -0.09) * lr, 0.04 * lr};
    const AntennaGeometry geo = antenna_geometry(side);
    Vec3 at = head, push{0, 0, 0};
    for (int i = 0; i < 3; ++i)
      for (int j = 0; j < 3; ++j) {
        at[static_cast<std::size_t>(i)] += rh[3 * i + j] * local[j];
        push[static_cast<std::size_t>(i)] += rh[3 * i + j] * geo.push[static_cast<std::size_t>(j)];
      }
    hear(src, at, push, h.mm_s[static_cast<std::size_t>(side)],
         h.hz[static_cast<std::size_t>(side)]);
  }
  return h;
}

// The ten JO channels of each antenna (zones A, B, C, E two each, D and F one).
inline std::vector<std::string> jo_labels() {
  std::vector<std::string> l;
  for (const char *side : {"lant", "rant"}) {
    for (const char *zone : {"a", "b", "c", "e"})
      for (int k = 0; k < 2; ++k)
        l.push_back(std::string("dros_s_jo_") + side + "_" + zone + "_" + std::to_string(k));
    for (const char *zone : {"d", "f"})
      l.push_back(std::string("dros_s_jo_") + side + "_" + zone);
  }
  return l;
}

}  // namespace song_test
