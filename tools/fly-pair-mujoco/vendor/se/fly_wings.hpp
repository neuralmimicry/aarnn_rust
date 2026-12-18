// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Wings of the DrosophilaMelanogaster body: flight MNs -> stroke envelope -> cycle-averaged
// quasi-steady aerodynamic force at each wing hinge (decision D2: the 200 Hz beat is
// averaged at the 8 ms step; the owner approved it on 14 Dec 2026).
//
// Power. The indirect flight muscles (DLM, DVM) are asynchronous and stretch-activated:
// their MNs fire at ~5 Hz against a ~200 Hz beat and set the mechanical power through the
// muscle's Ca2+ level, not the beat itself. Power rises with tau 0.44 s and falls with
// tau 1.79 s; raising the MN rate from 3 to 9 Hz gives 1.7x power, and aerodynamic power
// goes as (n * Phi)^3 (Gordon & Dickinson 2006 PNAS 103:4311). Excitation u = 1 is taken
// as 20 Hz, hover as 5 Hz (u = 0.25). The beat runs only while the power MNs keep the
// power above a small threshold: no power MN activity, no wingbeat, no lift.
//
// Tension muscles (ps, tp) stiffen the thorax and raise the frequency; at constant power
// the amplitude falls in proportion (n * Phi held). Steering muscles move that side's
// stroke reversals, deviation, angle of attack and rotation timing (fly_body.hpp table).
//
// Aerodynamics. Blade-element quasi-steady model with the Robofly translational
// coefficients C_L = 0.225 + 1.58 sin(2.13 a - 7.20), C_D = 1.92 - 1.55 cos(2.04 a - 9.82)
// (a in degrees; Dickinson, Lehmann & Sane 1999 Science 284:1954, as printed in Sane &
// Dickinson 2002 JEB 205:1087 eqs. 5-6) and rotational circulation C_rot = 1.55 (Sane &
// Dickinson 2002). Added mass and wake capture are not modelled (both average out over
// a cycle to first order). Forces are computed in model units with the model's wing
// (strips of the NeuroMechFly outline x S), the model's beat frequency (real / sqrt(S))
// and real air density, so force / weight is preserved by the Froude scaling (both scale
// as S^3). The Reynolds number is not preserved (it grows as S^1.5, ~150 -> ~3,500); the
// real-fly coefficients are used regardless. Body velocity and rotation enter every
// strip's relative airflow, so flapping counter-forces and torques appear by themselves.
//
// Sex (D58): each sex flaps its own wing (outline and hinges from body_spec*.json). The male
// is Froude-similar to the female (D30), so his hover beat is faster by 1/sqrt(r) (r: the
// length ratio) and his lift / weight is the female's (hover_kinematics).
//
// Hover kinematics (real fly, free hover): 218 Hz, stroke amplitude 140 deg, downstroke
// 53.8 % of the cycle (Fry, Sayaman & Dickinson 2005 JEB 208:2303 Table 1); body pitch
// about 45 deg with a near-horizontal stroke plane (ibid.), so the stroke plane is set 45
// deg to the robot frame; mid-stroke angle of attack 45 deg (literature value not
// verified in this work; see the ExecPlan).
//
// Webots-free; fly_body_io.hpp applies the forces and the kinematic wing pose.

#include <algorithm>
#include <array>
#include <cmath>
#include <vector>

#include "fly_body.hpp"
#include "fly_muscles.hpp"

namespace nm_webots::fly {

inline constexpr double kPi = 3.14159265358979323846;
inline double deg(double d) { return d * kPi / 180.0; }

struct HoverKinematics {
  double frequency_hz = 218.0;
  double amplitude_deg = 140.0;
  double downstroke_fraction = 0.538;
  double aoa_mid_deg = 45.0;
  double stroke_plane_deg = 45.0;   // stroke plane tilt to the robot x-y plane (nose-down)
  // Mean stroke angle in the stroke plane (+ forward). Trim value: the cycle-averaged
  // hover force passes through the body's centre of mass (zero pitch moment), computed
  // from the body's own geometry (tests.cpp checks it).
  double mean_stroke_deg = 2.0;
  double rotation_sharpness = 2.5;  // tanh shape of wing rotation at the reversals
  double power_excitation = 0.25;   // 5 Hz of the 20 Hz range
};

// Hover kinematics of one sex: the male's beat is the Froude-similar one (D30, D58).
inline HoverKinematics hover_kinematics(bool male, HoverKinematics h = {}) {
  if (male)
    h.frequency_hz /= std::sqrt(kMotorBodies[1].length_ratio);
  return h;
}

struct AeroConstants {
  double air_density = 1.2;  // kg m^-3
  double c_rot = 1.55;
};

inline double lift_coefficient(double aoa_deg) {
  return 0.225 + 1.58 * std::sin(deg(2.13 * aoa_deg - 7.20));
}
inline double drag_coefficient(double aoa_deg) {
  return 1.92 - 1.55 * std::cos(deg(2.04 * aoa_deg - 9.82));
}

// One wing's stroke for one cycle (real-fly angles; frequency real Hz).
struct WingEnvelope {
  bool powered = false;
  double frequency_hz = 0.0;
  double mean_stroke_rad = 0.0;
  double ventral_rad = 0.0;  // half-amplitude forward of the mean
  double dorsal_rad = 0.0;   // half-amplitude behind the mean
  double dev_ventral_rad = 0.0;
  double dev_dorsal_rad = 0.0;
  double aoa_down_rad = 0.0;
  double aoa_up_rad = 0.0;
  double rotation_cycles = 0.0;
  double downstroke_fraction = 0.538;
  double rotation_sharpness = 2.5;
};

// Cycle-averaged force and moment of one wing, model units, robot frame.
struct WingForce {
  std::array<double, 3> force{0, 0, 0};      // N
  std::array<double, 3> moment{0, 0, 0};     // N m about the hinge
};

using Vec3 = std::array<double, 3>;
inline Vec3 v_add(Vec3 a, Vec3 b) { return {a[0] + b[0], a[1] + b[1], a[2] + b[2]}; }
inline Vec3 v_sub(Vec3 a, Vec3 b) { return {a[0] - b[0], a[1] - b[1], a[2] - b[2]}; }
inline Vec3 v_mul(Vec3 a, double s) { return {a[0] * s, a[1] * s, a[2] * s}; }
inline double v_dot(Vec3 a, Vec3 b) { return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]; }
inline Vec3 v_cross(Vec3 a, Vec3 b) {
  return {a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]};
}
inline double v_norm(Vec3 a) { return std::sqrt(v_dot(a, a)); }

// Stroke-plane frame of one wing in the robot frame: x_p forward and down the tilted plane,
// y_p lateral (outward), z_p the plane normal (up and forward).
struct StrokePlane {
  Vec3 x, y, z;
};
inline StrokePlane stroke_plane(bool right, double tilt_rad) {
  const double c = std::cos(tilt_rad), s = std::sin(tilt_rad);
  return {{c, 0.0, -s}, {0.0, right ? -1.0 : 1.0, 0.0}, {s, 0.0, c}};
}

// Phase angle theta (0: dorsal reversal, pi: ventral reversal) at cycle fraction t.
inline double stroke_phase(double t, double d, double *theta_dot_per_cycle) {
  t -= std::floor(t);
  if (t < d) {
    if (theta_dot_per_cycle)
      *theta_dot_per_cycle = kPi / d;
    return kPi * t / d;
  }
  if (theta_dot_per_cycle)
    *theta_dot_per_cycle = kPi / (1.0 - d);
  return kPi + kPi * (t - d) / (1.0 - d);
}

// Wing kinematics at cycle fraction t: in-plane stroke psi, deviation delta and geometric
// angle of attack alpha, with their rates per cycle.
struct WingPhase {
  double psi, delta, alpha;
  double psi_dot, delta_dot, alpha_dot;  // per cycle (multiply by frequency for rad/s)
  bool downstroke;
};

inline double alpha_at(const WingEnvelope &w, double theta) {
  const bool down = std::fmod(theta, 2.0 * kPi) < kPi;
  const double half = down ? w.aoa_down_rad : w.aoa_up_rad;
  const double c = w.rotation_sharpness;
  const double shape = std::fabs(std::tanh(c * std::sin(theta + 2.0 * kPi * w.rotation_cycles))) /
                       std::tanh(c);
  return 0.5 * kPi - (0.5 * kPi - half) * shape;
}

inline WingPhase wing_phase(const WingEnvelope &w, double t) {
  double rate = 0.0;
  const double theta = stroke_phase(t, w.downstroke_fraction, &rate);
  const double mid = w.mean_stroke_rad + 0.5 * (w.ventral_rad - w.dorsal_rad);
  const double half = 0.5 * (w.ventral_rad + w.dorsal_rad);
  WingPhase p{};
  p.downstroke = theta < kPi;
  p.psi = mid - half * std::cos(theta);
  p.psi_dot = half * std::sin(theta) * rate;
  const double up = 0.5 * (1.0 + std::cos(theta));  // 1 at dorsal, 0 at ventral reversal
  p.delta = w.dev_dorsal_rad * up + w.dev_ventral_rad * (1.0 - up);
  p.delta_dot = (w.dev_ventral_rad - w.dev_dorsal_rad) * 0.5 * std::sin(theta) * rate;
  p.alpha = alpha_at(w, theta);
  const double h = 1e-4;
  p.alpha_dot = (alpha_at(w, theta + h) - alpha_at(w, theta - h)) / (2.0 * h) * rate;
  return p;
}

// Body state for the airflow, model units in the robot frame.
struct BodyMotion {
  Vec3 velocity{0, 0, 0};          // m/s of the robot origin
  Vec3 angular_velocity{0, 0, 0};  // rad/s
};

// Cycle-averaged quasi-steady force of one wing of `fly` (its hinge and its wing strips,
// (r, chord) of the real wing in mm from the hinge).
inline WingForce wing_force(const WingEnvelope &w, bool right, const HoverKinematics &hover,
                            const BodyMotion &body = {}, const AeroConstants &air = {},
                            int phases = 32, int strip_step = 4,
                            const MotorBody &fly = kMotorBodies[0]) {
  WingForce out;
  if (!w.powered || w.frequency_hz <= 0.0)
    return out;
  const double s = kBodyScale;
  const double model_frequency = w.frequency_hz / time_stretch();
  const double *hinge_mm = right ? fly.wing_hinge_right_real_mm : fly.wing_hinge_left_real_mm;
  const auto *strips = fly.wing_strips_real_mm;
  const Vec3 hinge{hinge_mm[0] * s * 1e-3, hinge_mm[1] * s * 1e-3, hinge_mm[2] * s * 1e-3};
  const StrokePlane plane = stroke_plane(right, deg(hover.stroke_plane_deg));
  Vec3 force{0, 0, 0}, moment{0, 0, 0};
  for (int k = 0; k < phases; ++k) {
    const WingPhase p = wing_phase(w, (k + 0.5) / phases);
    const double cp = std::cos(p.psi), sp = std::sin(p.psi);
    const double cd = std::cos(p.delta), sd = std::sin(p.delta);
    const Vec3 e = v_add(v_add(v_mul(plane.x, sp * cd), v_mul(plane.y, cp * cd)),
                         v_mul(plane.z, sd));
    const Vec3 de_dpsi = v_sub(v_mul(plane.x, cp * cd), v_mul(plane.y, sp * cd));
    const Vec3 de_ddelta = v_add(v_sub(v_mul(plane.x, -sp * sd), v_mul(plane.y, cp * sd)),
                                 v_mul(plane.z, cd));
    // span direction rate (1/s, model time)
    const Vec3 edot = v_mul(v_add(v_mul(de_dpsi, p.psi_dot), v_mul(de_ddelta, p.delta_dot)),
                            model_frequency);
    const double edot_norm = v_norm(edot);
    if (edot_norm < 1e-9)
      continue;
    const Vec3 t_hat = v_mul(edot, 1.0 / edot_norm);
    Vec3 up = v_sub(plane.z, v_add(v_mul(e, v_dot(plane.z, e)), v_mul(t_hat, v_dot(plane.z, t_hat))));
    const double up_norm = v_norm(up);
    if (up_norm < 1e-9)
      continue;
    up = v_mul(up, 1.0 / up_norm);
    const Vec3 chord = v_add(v_mul(t_hat, std::cos(p.alpha)), v_mul(up, std::sin(p.alpha)));
    const double alpha_rate = p.alpha_dot * model_frequency;
    for (int i = 0; i + strip_step < kWingStrips; i += strip_step) {
      const double r0 = strips[i][0], r1 = strips[i + strip_step][0];
      const double c0 = strips[i][1], c1 = strips[i + strip_step][1];
      const double r_mid = 0.5 * (r0 + r1);
      if (r_mid <= 0.0)
        continue;
      const double r = r_mid * s * 1e-3;
      const double c = 0.5 * (c0 + c1) * s * 1e-3;
      const double dr = (r1 - r0) * s * 1e-3;
      const Vec3 at = v_add(hinge, v_mul(e, r));
      // velocity of the strip through the air (still air)
      const Vec3 v = v_add(v_add(v_mul(edot, r), body.velocity),
                           v_cross(body.angular_velocity, at));
      const Vec3 w_perp = v_sub(v, v_mul(e, v_dot(v, e)));
      const double speed = v_norm(w_perp);
      if (speed < 1e-9)
        continue;
      const Vec3 w_hat = v_mul(w_perp, 1.0 / speed);
      Vec3 lead = chord;
      double cos_a = v_dot(lead, w_hat);
      if (cos_a < 0.0) {  // flow from the trailing edge: the other edge leads
        lead = v_mul(lead, -1.0);
        cos_a = -cos_a;
      }
      Vec3 n = v_sub(lead, v_mul(w_hat, cos_a));
      const double sin_a = v_norm(n);
      const double aoa = std::atan2(sin_a, cos_a) * 180.0 / kPi;
      const double q = 0.5 * air.air_density * speed * speed * c * dr;
      Vec3 df = v_mul(w_hat, -drag_coefficient(aoa) * q);
      if (sin_a > 1e-9) {
        n = v_mul(n, 1.0 / sin_a);
        df = v_add(df, v_mul(n, lift_coefficient(aoa) * q));
        // rotational circulation, normal to the plate on the lift side
        Vec3 normal = v_cross(e, chord);
        if (v_dot(normal, n) < 0.0)
          normal = v_mul(normal, -1.0);
        df = v_add(df, v_mul(normal, air.c_rot * air.air_density * alpha_rate * c * c * speed * dr));
      }
      force = v_add(force, df);
      moment = v_add(moment, v_cross(v_mul(e, r), df));
    }
  }
  out.force = v_mul(force, 1.0 / phases);
  out.moment = v_mul(moment, 1.0 / phases);
  return out;
}

// Kinematic wing pose (visual) at cycle fraction t: stroke and deviation DOF angles for the
// span direction, and the wing pitch offset from rest (+ nose-up) for the chord.
struct WingPose {
  double stroke, deviation, pitch_offset;
};
inline WingPose wing_pose(const WingEnvelope &w, bool right, const HoverKinematics &hover,
                          double t) {
  const WingPhase p = wing_phase(w, t);
  const StrokePlane plane = stroke_plane(right, deg(hover.stroke_plane_deg));
  const Vec3 e = v_add(v_add(v_mul(plane.x, std::sin(p.psi) * std::cos(p.delta)),
                             v_mul(plane.y, std::cos(p.psi) * std::cos(p.delta))),
                       v_mul(plane.z, std::sin(p.delta)));
  const double lateral = right ? -e[1] : e[1];
  WingPose pose;
  pose.deviation = std::asin(std::clamp(e[2], -1.0, 1.0));
  pose.stroke = std::atan2(e[0], lateral);
  // pronated downstroke (leading edge forward-down), supinated upstroke
  pose.pitch_offset = (p.downstroke ? 1.0 : -1.0) * (0.5 * kPi - p.alpha);
  return pose;
}

// Flight muscles of both wings: activation dynamics and the stroke envelope.
class FlyWingMuscles {
 public:
  FlyWingMuscles() = default;
  explicit FlyWingMuscles(const FlyMotorMap &map, HoverKinematics hover = {})
      : hover_(hover) {
    configure(map);
  }

  // The body's sex sets the hover beat (hover_kinematics); configure() keeps it.
  void set_sex(bool male) {
    male_ = male;
    hover_ = hover_kinematics(male);
  }
  bool male() const { return male_; }

  void configure(const FlyMotorMap &map) {
    channels_.clear();
    for (std::size_t o = 0; o < map.outputs.size(); ++o) {
      const auto &spec = map.outputs[o];
      if (spec.effector != Effector::wing || spec.flight_class < 0)
        continue;
      channels_.push_back({static_cast<int>(o), spec.flight_class, spec.side == "right"});
    }
    for (auto &side : activation_)
      side.fill(0.0);
    power_ = 0.0;
    phase_ = 0.0;
    flying_ = false;
  }

  std::size_t channels() const { return channels_.size(); }
  const HoverKinematics &hover() const { return hover_; }
  bool flying() const { return flying_; }
  double power() const { return power_; }
  double activation(bool right, int flight_class) const {
    return activation_[right ? 1 : 0][static_cast<std::size_t>(flight_class)];
  }
  double phase() const { return phase_; }

  // Set class activations directly (probes and tests), bypassing the MN dynamics.
  void set_activation(bool right, int flight_class, double value) {
    activation_[right ? 1 : 0][static_cast<std::size_t>(flight_class)] = value;
  }
  void set_power(double value) {
    power_ = value;
    flying_ = power_ >= kPowerOn;
  }

  // excitation: per network output (0..1); dt in model ms.
  void step(const std::vector<double> &excitation, double dt_model_ms) {
    const ActivationKinetics fast = activation_kinetics(MnKinetics::fast);
    std::array<std::array<double, kFlightMuscles.size()>, 2> drive{};
    std::array<std::array<int, kFlightMuscles.size()>, 2> count{};
    double power_drive = 0.0;
    int power_count = 0;
    for (const auto &ch : channels_) {
      const double u = static_cast<std::size_t>(ch.output) < excitation.size()
                           ? std::clamp(excitation[static_cast<std::size_t>(ch.output)], 0.0, 1.0)
                           : 0.0;
      const auto &cls = kFlightMuscles[static_cast<std::size_t>(ch.flight_class)];
      if (cls.group == FlightGroup::power) {
        power_drive += u;
        ++power_count;
      } else {
        drive[ch.right][static_cast<std::size_t>(ch.flight_class)] += u;
        ++count[ch.right][static_cast<std::size_t>(ch.flight_class)];
      }
    }
    for (int side = 0; side < 2; ++side)
      for (std::size_t c = 0; c < kFlightMuscles.size(); ++c) {
        if (kFlightMuscles[c].group == FlightGroup::power)
          continue;
        const double u = count[side][c] ? drive[side][c] / count[side][c] : 0.0;
        activation_[side][c] = activation_step(activation_[side][c], u, dt_model_ms, fast);
      }
    // power: the Ca2+-limited power of the asynchronous muscles, shared by both wings
    const double u_power = power_count ? power_drive / power_count : 0.0;
    power_ = activation_step(power_, u_power, dt_model_ms, {440.0, 1790.0});
    if (!flying_ && power_ >= kPowerOn)
      flying_ = true;
    else if (flying_ && power_ < kPowerOff)
      flying_ = false;
    const WingEnvelope left = envelope(false);
    phase_ += dt_model_ms * 1e-3 * left.frequency_hz / time_stretch();
    phase_ -= std::floor(phase_);
  }

  // Mechanical power relative to hover (Gordon & Dickinson 2006: linear in MN rate,
  // 3 -> 9 Hz = 1.7x).
  double power_ratio() const {
    const auto rel = [](double hz) { return 0.65 + 0.1167 * hz; };
    return rel(20.0 * power_) / rel(20.0 * hover_.power_excitation);
  }

  WingEnvelope envelope(bool right) const {
    WingEnvelope w;
    w.downstroke_fraction = hover_.downstroke_fraction;
    w.rotation_sharpness = hover_.rotation_sharpness;
    w.powered = flying_;
    if (!flying_)
      return w;
    const auto &a = activation_[right ? 1 : 0];
    double tension = 0.0, amp_v = 0, amp_d = 0, dev_v = 0, dev_d = 0, aoa_d = 0, aoa_u = 0,
           rot = 0;
    for (std::size_t c = 0; c < kFlightMuscles.size(); ++c) {
      const auto &cls = kFlightMuscles[c];
      if (cls.group == FlightGroup::power)
        continue;
      const double x = a[c] - cls.hover_activation;
      tension += x * cls.d_frequency_frac;
      amp_v += x * cls.d_amp_ventral_deg;
      amp_d += x * cls.d_amp_dorsal_deg;
      dev_v += x * cls.d_dev_ventral_deg;
      dev_d += x * cls.d_dev_dorsal_deg;
      aoa_d += x * cls.d_aoa_down_deg;
      aoa_u += x * cls.d_aoa_up_deg;
      rot += x * cls.d_rotation_cycles;
    }
    // aerodynamic power ~ (n Phi)^3: power sets n * Phi, tension shifts n against Phi
    const double k = std::cbrt(std::max(0.0, power_ratio()));
    const double split = std::sqrt(k);
    const double stiff = std::max(0.5, 1.0 + tension);
    w.frequency_hz = hover_.frequency_hz * split * stiff;
    const double half = 0.5 * deg(hover_.amplitude_deg) * split / stiff;
    w.mean_stroke_rad = deg(hover_.mean_stroke_deg);
    w.ventral_rad = std::max(0.0, half + deg(amp_v));
    w.dorsal_rad = std::max(0.0, half + deg(amp_d));
    w.dev_ventral_rad = deg(dev_v);
    w.dev_dorsal_rad = deg(dev_d);
    w.aoa_down_rad = std::clamp(deg(hover_.aoa_mid_deg + aoa_d), deg(5.0), deg(85.0));
    w.aoa_up_rad = std::clamp(deg(hover_.aoa_mid_deg + aoa_u), deg(5.0), deg(85.0));
    w.rotation_cycles = rot;
    return w;
  }

  static constexpr double kPowerOn = 0.05;   // ~1 Hz power MN firing starts the beat
  static constexpr double kPowerOff = 0.03;

 private:
  struct Channel {
    int output;
    int flight_class;
    bool right;
  };
  HoverKinematics hover_;
  bool male_ = false;
  std::vector<Channel> channels_;
  std::array<std::array<double, kFlightMuscles.size()>, 2> activation_{};
  double power_ = 0.0;
  double phase_ = 0.0;
  bool flying_ = false;
};

}  // namespace nm_webots::fly
