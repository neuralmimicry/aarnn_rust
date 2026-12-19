// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Near-field sound of a beating wing, for another fly's Johnston's organ (fly-pair world).
//
// A Drosophila wing beats at 150-300 Hz, where the wavelength (> 1 m) is three orders of
// magnitude longer than the millimetre distances between courting flies. There the sound
// is the incompressible near field of an oscillating dipole: particle velocity falls as
// 1/r^3 and points along 3 (a.r) r - a, twice as strong on the axis as broadside (Lamb,
// Hydrodynamics, sec. 92; Bennet-Clark 1971 Nature 234:255 for insect song). The
// antenna's receiver turns with the air particles, not with pressure, so this field is
// what it hears (Göpfert & Robert 2002 J Exp Biol 205:1199).
//
// The source comes from the wing's own simulated state (fly_wings.hpp): no powered wing,
// no sound. Courtship song is the male extending one wing and vibrating it (Morley et al.
// 2018 J Acoust Soc Am 144:734); it appears here only if the wing motor produces that
// state (the song mechanics of fly_wings.hpp: an extended wing vibrating below flight
// power, vibrating_wing_sound). Nothing is synthesised.
//
// Dipole moment of one wing: a flat plate moving through still air carries the fluid of
// its added mass, pi (c/2)^2 dr per strip of the real wing outline (MotorBody strips, r
// and chord c in real mm from the hinge), with the plate's normal velocity, so the dipole
// is the added volume times the velocity projected on the plate normal. At angle of
// attack alpha a plate moving along the stroke at speed v gives v sin(alpha) along its
// normal: v sin^2(alpha) along the stroke and v sin(alpha) cos(alpha) against the
// stroke-plane normal. The stroke part reverses with the stroke, so it sounds at the
// wingbeat frequency; the normal part does not reverse (the wing supinates at each
// reversal), so it is a steady downwash plus a second harmonic (|cos| has a 2f component
// of 4/(3 pi) of its peak). The stroke speed is taken sinusoidal, its peak omega r with
// omega = 2 pi f times the half amplitude. Real units throughout: mm, s, mm^4/s, mm/s.

#include <algorithm>
#include <array>
#include <cmath>

#include "fly_senses.hpp"
#include "fly_wings.hpp"

namespace nm_webots::fly {

// One wing's sound: carrier 0 the fundamental along the stroke, carrier 1 the second
// harmonic along the stroke-plane normal.
struct WingSound {
  Vec3 centre_real_mm{0, 0, 0};             // dipole centre, real mm (robot frame from the root)
  std::array<Vec3, kSoundCarriers> axis{};  // unit dipole axes
  std::array<double, kSoundCarriers> moment_mm4_s{};  // dipole moment amplitudes, mm^4/s
  std::array<double, kSoundCarriers> hz{};            // carrier frequencies, real Hz
  bool any() const { return moment_mm4_s[0] > 0.0 || moment_mm4_s[1] > 0.0; }
};

inline Vec3 song_unit(Vec3 a) {
  const double n = v_norm(a);
  return n > 1e-12 ? v_mul(a, 1.0 / n) : Vec3{0, 0, 0};
}

// Added volume of the wing's strips times r, and times r^2 (real mm^4 and mm^5).
inline std::array<double, 2> wing_added_volume_moments(const MotorBody &fly) {
  const auto *strips = fly.wing_strips_real_mm;
  double volume_r = 0.0, volume_r2 = 0.0;
  for (int i = 0; i + 1 < kWingStrips; ++i) {
    const double r = 0.5 * (strips[i][0] + strips[i + 1][0]);
    const double c = 0.5 * (strips[i][1] + strips[i + 1][1]);
    const double dr = strips[i + 1][0] - strips[i][0];
    if (r <= 0.0 || dr <= 0.0)
      continue;
    const double volume = kPi * 0.25 * c * c * dr;
    volume_r += volume * r;
    volume_r2 += volume * r * r;
  }
  return {volume_r, volume_r2};
}

// The sound of a vibrating extended wing (song mechanics, fly_wings.hpp): a flat plate at
// the angle of attack alpha that does not rotate, so only its motion along the fixed plate
// normal carries added volume. Carrier 0: the sine, a stroke oscillation of half amplitude
// ventral_rad at frequency_hz (normal part sin alpha). Carrier 1: the hinge's free ring,
// plate-normal amplitude ring_rad at ring_hz, velocity amplitude omega0 ring_rad with the
// hinge's own undamped omega0 (above the sine's: fly_wings.hpp).
inline WingSound vibrating_wing_sound(const WingEnvelope &w, bool right, const MotorBody &fly) {
  WingSound out;
  const auto [volume_r, volume_r2] = wing_added_volume_moments(fly);
  const double omega0 = 2.0 * kPi * w.frequency_hz;
  if (!(volume_r > 0.0) || !(omega0 > 0.0))
    return out;
  WingEnvelope still = w;  // the present rest pose and offsets, without the sine
  still.ventral_rad = 0.0;
  const WingPose pose = rest_pose(still, folded_wing_pose(right), 0.0);
  const double side = right ? -1.0 : 1.0, cs = std::cos(pose.stroke), ss = std::sin(pose.stroke),
               cd = std::cos(pose.deviation), sd = std::sin(pose.deviation);
  const Vec3 e{ss * cd, side * cs * cd, sd};  // span (wing_pose's convention)
  const Vec3 stroke = song_unit(Vec3{cs * cd, -side * ss * cd, 0.0});  // d e / d stroke
  const Vec3 z{0, 0, 1};
  const Vec3 up =
      song_unit(v_sub(z, v_add(v_mul(e, v_dot(z, e)), v_mul(stroke, v_dot(z, stroke)))));
  const double alpha = w.aoa_down_rad;
  const double *hinge = right ? fly.wing_hinge_right_real_mm : fly.wing_hinge_left_real_mm;
  out.centre_real_mm = v_add(Vec3{hinge[0], hinge[1], hinge[2]}, v_mul(e, volume_r2 / volume_r));
  const Vec3 normal = song_unit(v_sub(v_mul(up, std::cos(alpha)), v_mul(stroke, std::sin(alpha))));
  out.axis[0] = out.axis[1] = normal;
  if (w.ventral_rad > 0.0) {
    out.moment_mm4_s[0] = omega0 * w.ventral_rad * volume_r * std::sin(alpha);
    out.hz[0] = w.frequency_hz;
  }
  if (w.ring_rad > 0.0 && w.ring_hz > 0.0) {
    const double z = FlyWingMuscles::zeta();
    const double ring_omega0 = 2.0 * kPi * w.ring_hz / std::sqrt(1.0 - z * z);
    out.moment_mm4_s[1] = ring_omega0 * w.ring_rad * volume_r;
    out.hz[1] = w.ring_hz;
  }
  return out;
}

// The sound source of one wing (robot frame), from its stroke envelope.
inline WingSound wing_sound(const WingEnvelope &w, bool right, const HoverKinematics &hover,
                            const MotorBody &fly) {
  WingSound out;
  if (!w.powered || !(w.frequency_hz > 0.0))
    return out;
  if (w.vibration)
    return vibrating_wing_sound(w, right, fly);
  const double half = 0.5 * (w.ventral_rad + w.dorsal_rad);
  const double omega = 2.0 * kPi * w.frequency_hz * half;
  const double alpha = 0.5 * (w.aoa_down_rad + w.aoa_up_rad);
  const auto [volume_r, volume_r2] = wing_added_volume_moments(fly);
  if (!(volume_r > 0.0) || !(omega > 0.0))
    return out;
  // the span and stroke direction at mid-stroke (the frame of fly_wings.hpp wing_force)
  const StrokePlane plane = stroke_plane(right, deg(hover.stroke_plane_deg));
  const double psi = w.mean_stroke_rad + 0.5 * (w.ventral_rad - w.dorsal_rad);
  const double delta = 0.5 * (w.dev_ventral_rad + w.dev_dorsal_rad);
  const double cp = std::cos(psi), sp = std::sin(psi), cd = std::cos(delta), sd = std::sin(delta);
  const Vec3 e = v_add(v_add(v_mul(plane.x, sp * cd), v_mul(plane.y, cp * cd)), v_mul(plane.z, sd));
  const Vec3 stroke = song_unit(v_sub(v_mul(plane.x, cp * cd), v_mul(plane.y, sp * cd)));
  const Vec3 up = song_unit(
      v_sub(plane.z, v_add(v_mul(e, v_dot(plane.z, e)), v_mul(stroke, v_dot(plane.z, stroke)))));
  const double *hinge = right ? fly.wing_hinge_right_real_mm : fly.wing_hinge_left_real_mm;
  // the centre of the moment along the span: sum volume r^2 / sum volume r
  out.centre_real_mm = v_add(Vec3{hinge[0], hinge[1], hinge[2]}, v_mul(e, volume_r2 / volume_r));
  // Both axes are polar vectors (the direction the air is pushed): the two wings' are
  // mirror images, and in phase when the wings beat together.
  out.axis = {stroke, v_mul(up, -1.0)};
  const double sa = std::sin(alpha), ca = std::cos(alpha);
  out.moment_mm4_s = {omega * volume_r * sa * sa, omega * volume_r * sa * ca * 4.0 / (3.0 * kPi)};
  out.hz = {w.frequency_hz, 2.0 * w.frequency_hz};
  return out;
}

// The source in another frame: rotation `r` (row-major 3x3, robot to world) and the
// robot origin `origin_real_mm` in that frame.
inline WingSound transformed(const WingSound &s, const double *r, const Vec3 &origin_real_mm) {
  auto rot = [r](const Vec3 &v) {
    return Vec3{r[0] * v[0] + r[1] * v[1] + r[2] * v[2], r[3] * v[0] + r[4] * v[1] + r[5] * v[2],
                r[6] * v[0] + r[7] * v[1] + r[8] * v[2]};
  };
  WingSound out = s;
  out.centre_real_mm = v_add(origin_real_mm, rot(s.centre_real_mm));
  for (auto &a : out.axis)
    a = rot(a);
  return out;
}

// Near-field particle velocity (real mm/s) at `at` of a dipole of moment `moment` (mm^4/s)
// along the unit `axis` centred at `centre` (all real mm, one frame). Within about a chord
// of the wing the point dipole no longer holds: the distance is clamped to r_min_mm.
inline Vec3 dipole_velocity(const Vec3 &centre, const Vec3 &axis, double moment, const Vec3 &at,
                            double r_min_mm = 0.8) {
  const Vec3 d = v_sub(at, centre);
  const double r = std::max(r_min_mm, v_norm(d));
  const Vec3 rh = v_norm(d) > 1e-12 ? v_mul(d, 1.0 / v_norm(d)) : axis;
  const double k = moment / (4.0 * kPi * r * r * r);
  return v_mul(v_sub(v_mul(rh, 3.0 * v_dot(axis, rh)), axis), k);
}

// What one arista at `at`, whose receiver turns along the unit `push`, hears of the wings
// `src` (one frame, real mm): per carrier slot, the amplitude along push and its
// frequency. Sources at one frequency (within 1 %: the two wings of one beating fly) add
// in phase; different frequencies (a song carrier and the other fly's flight tone) add in
// power, the slot's frequency then their power-weighted mean.
template <std::size_t N>
inline void hear(const std::array<WingSound, N> &src, const Vec3 &at, const Vec3 &push,
                 std::array<double, kSoundCarriers> &mm_s, std::array<double, kSoundCarriers> &hz) {
  for (std::size_t k = 0; k < static_cast<std::size_t>(kSoundCarriers); ++k) {
    std::array<bool, N> done{};
    double power = 0.0, power_hz = 0.0, single_mm_s = 0.0, single_hz = 0.0;
    int groups = 0;
    for (std::size_t g = 0; g < N; ++g) {
      if (done[g] || !(src[g].moment_mm4_s[k] > 0.0))
        continue;
      Vec3 u{0, 0, 0};
      double f = 0.0, weight = 0.0;
      for (std::size_t i = g; i < N; ++i) {
        const WingSound &w = src[i];
        if (done[i] || !(w.moment_mm4_s[k] > 0.0) ||
            std::abs(w.hz[k] - src[g].hz[k]) > 0.01 * src[g].hz[k])
          continue;
        done[i] = true;
        const Vec3 uw = dipole_velocity(w.centre_real_mm, w.axis[k], w.moment_mm4_s[k], at);
        u = v_add(u, uw);
        f += v_norm(uw) * w.hz[k];
        weight += v_norm(uw);
      }
      single_mm_s = std::abs(v_dot(u, push));
      single_hz = weight > 0.0 ? f / weight : 0.0;
      power += single_mm_s * single_mm_s;
      power_hz += single_mm_s * single_mm_s * single_hz;
      ++groups;
    }
    if (groups <= 1) {
      mm_s[k] = single_mm_s;
      hz[k] = single_hz;
    } else {
      mm_s[k] = std::sqrt(power);
      hz[k] = power > 0.0 ? power_hz / power : 0.0;
    }
  }
}

}  // namespace nm_webots::fly
