// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Wings of the DrosophilaMelanogaster body: flight MNs -> stroke envelope -> cycle-averaged
// quasi-steady aerodynamic force at each wing hinge (decision D2: the 200 Hz beat is
// averaged at the 8 ms step; the owner approved it on 14 Dec 2026).
//
// Power ([M] measured, [E] estimated, [D] derived or a design choice). The indirect flight
// muscles (DLM, DVM) are asynchronous and stretch-activated: their MNs fire at ~5 Hz against
// a ~200 Hz beat and set the mechanical power through the muscle's Ca2+ level, not the beat
// itself. The IFM activation A (power_) follows the mean power-MN RATE with the kinetics of
// the MECHANICAL POWER that Gordon & Dickinson measured after a step in MN rate:
// rise tau 0.442 s, fall tau 1.79 s [M] (2006 PNAS 103:4311, Fig. 1d, PMID 16537527,
// doi:10.1073/pnas.0510109103; they report no Ca2+ time constant, and none is published for
// the IFM in vivo, so using these as the Ca2+-like integrator is [E]). Raising the MN rate
// from 3 to 9 Hz gives 1.7x power [M] (ibid.), power is linear in the IFM Ca2+ level [M]
// (Lehmann, Skandalis & Berthe 2013 J R Soc Interface 10:20121050, PMID 23486171,
// doi:10.1098/rsif.2012.1050), and aerodynamic power goes as (n * Phi)^3. Excitation u = 1 is
// 20 Hz on the spike drive's scale, which runs in brain (model) time (fly_mn_rate_drive.hpp),
// i.e. 57 Hz real. Hover is 5 Hz REAL (r17; it was 5 Hz brain = 14 Hz real before): u = 5 /
// (20 x sqrt 8) = 0.088 [M: Gordon & Dickinson's relation is in real MN rates, 3 -> 9 Hz =
// 1.7x power; DLMs fire 4.25 +- 0.9 Hz in sustained tethered flight, Iyengar & Wu 2014], and
// power_ratio() applies G&D's relation to the real rate.
// The rate is a causal estimate: the mean of the power MNs' spike traces through a first-order
// low-pass of tau kPowerRateTauMs = 200 ms real [D]. Fed the spike traces directly, A (whose
// rise is faster than its fall) rectified their ripple and settled up to 30 % above the mean,
// so the beat started at 1.7 Hz real. With the 200 ms window a regular train settles within
// 4 % of its mean (the spike drive's own 2 ms sampling gives 2 % of that); the window adds
// about 0.2 s to the rise, which G&D's 0.442 s step response already contains in part.
// Thorax drive: the thorax oscillates while A >= u(2.2 Hz) and stops below u(1.2 Hz), real
// mean power-MN rates (power_on, power_off) [D from M: 2.2 Hz is the lowest individual mean
// DLM rate in sustained tethered flight, 4.25 +- 0.9 Hz overall (Iyengar & Wu 2014
// J Neurogenet 28:316, PMID 25159538, doi:10.3109/01677063.2014.957827); DLMs also fire
// outside flight, in grooming bursts of mean ISI^-1 0.4-1.2 Hz (Lee, Iyengar & Wu 2019
// J Neurogenet 33:125, PMID 30982417, doi:10.1080/01677063.2019.1581188) and in song]. No
// source gives a resting DLM rate or a minimum rate to start the beat.
// Unfold state and clutch: each wing has an extension E (0 folded, 1 open). The direct wing
// opener b2 (= pa3) opens it [M: Card & Dickinson 2008 JEB 211:341, PMID 18203989,
// doi:10.1242/jeb.012682, citing Wisser & Nachtigall 1984]; the third axillary muscle iii1
// folds it [E: Melis 2023 thesis, as cited in fly_body.hpp]. b1, b3, i2 and iii3 are tonic in
// flight (Lindsay, Sustar & Dickinson 2017 Curr Biol 27:345, PMID 28132816,
// doi:10.1016/j.cub.2016.12.018) and are neither openers nor folders. The hinge is bistable
// [D]: a wing opens when the opener's activation exceeds the folder's by kLatchMargin (a
// burst of two or more spikes within a few ms, not an isolated spike) and stays open (b2 is
// phasic in flight, so a held-open wing cannot need it) until the folder exceeds the opener
// by the same margin. E relaxes towards open with tau 4.8 ms [D from M: voluntary take-off
// opens a wing in 10.75-11.5 ms (Card & Dickinson 2008 Table 1), about 2.3 tau] and towards
// folded with tau 50 ms [E]. A folded wing is disengaged by the wing-hinge clutch [M
// qualitative: Deora, Singh & Sane 2015 PNAS 112:1481, PMID 25605915,
// doi:10.1073/pnas.1412279112]. Flight engagement is bilateral (r18b) [D from M]: the wings
// stroke at flight kinematics (stroke, make lift, sound) only while the thorax drive runs AND
// BOTH wings are open (E >= 0.9). At flight onset the CNS "synchronously engage[s] hinges of
// the left and right wings", through neurons that "do not control unilateral wing extension
// during courtship" (Sadaf et al. 2015 Curr Biol 25:80, PMID 25496964,
// doi:10.1016/j.cub.2014.10.069); song and flight are distinct, exclusive configurations
// (O'Sullivan et al. 2018, below); a standing fly with one wing extended and its indirect
// flight muscles firing sings, it does not fly (IFM units fire tonically during song at an
// inter-spike interval about twice the ~35 ms pulse interval: Coen et al. 2016 Neuron 89:629,
// PMID 26844835, doi:10.1016/j.neuron.2015.12.035; one wing at a time, at a quarter of the
// flight amplitude: Chakravorty et al. 2014 PLoS One 9:e90077, PMID 24587213, citing a
// reference not resolved here, so that ratio is not used). A lone open wing on a beating
// thorax therefore takes the song envelope (below), not the flight stroke. No power MN
// activity, no wingbeat; no opener activity on both sides, no wingbeat either. Nothing here
// decides to fly. The world's wingbeat senses (haltere, wing and tegula CS, notum) follow
// flying(), i.e. the bilateral flight engagement: a thorax beat without it is not sensed [D;
// no source measures it].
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
// Song mechanics (set_song(true); off by default, so the fleet keeps the flight-only wing).
// Song and flight use most of the same wing muscles in distinct configurations, are
// exclusive, and the flight command overrides song (O'Sullivan et al. 2018 Curr Biol
// 28:2705, PMID 30146152, doi:10.1016/j.cub.2018.06.038): engaged wings (both open on a
// beating thorax) take the flight envelope above, unchanged. Any other wing is its own
// side's: nothing here decides to sing, every quantity follows that side's muscle
// activations.
//   - Extension: the unfold state E above (opener b2, folder iii1, bistable). Song and
//     flight share it: a song wing is an open wing outside the bilateral flight engagement,
//     on a thorax below the flight drive or with the other wing folded (r18b).
//   - The extended wing on its hinge is a damped resonator (second order, exact for a
//     forcing held over each step): its resonance is 240 Hz for the male, the median
//     intrapulse frequency of D. melanogaster (range 150-350 Hz), which, unlike the sine
//     and flight frequencies, IFM myosin mutations leave unchanged (Chakravorty et al. 2014
//     PLoS One 9:e90077), so it is set by the passive thorax and hinge (the female's is
//     Froude-scaled). The tension muscles stiffen it as in flight (ps1 is required for a
//     feature of pulse song: Shirangi et al. 2013 Cell Rep 5:678), and Q = 2, so a free
//     ring loses 80 % per cycle (wild-type pulses are mostly monocyclic: Yokokura et al.
//     1995 Jpn J Genet 70:103; Q is an estimate).
//   - Pulses: each direct steering muscle holds the extended wing at a static stroke and
//     deviation offset in proportion to its force (its kFlightMuscles reversal shifts times
//     a compliance, an estimate). A phasic muscle's force is its twitch: it follows each
//     spike within a wing stroke and decays quickly (b2 spikes give all-or-none changes
//     within one stroke, while b1 is graded and tonic: Tu & Dickinson 1996 J Comp Physiol A
//     178:813; rise 1 ms and decay 4 ms real, estimates within that bound). A tonic
//     muscle's force is its graded activation, so a tonic b1 holds the extended wing quiet.
//     A phasic twitch moves the equilibrium faster than the hinge can follow and the wing
//     rings at the damped resonance. The activation of the flight path (fly_muscles.hpp)
//     still sets extension, sine gating and tension. Pulses and their intervals are therefore
//     those of the motoneuron twitches (the thoracic dPR1/vPR6/vMS11 pattern generator
//     times them: von Philipsborn et al. 2011 Neuron 69:509), their carrier and cycles per
//     pulse those of the hinge. The indirect flight muscle units also fire before each
//     pulse (Ewing 1977, in Chakravorty et al. 2014), but how their slow Ca2+-activated
//     tension makes a one-cycle pulse is unresolved, so they do not excite the hinge here.
//   - Sine: a sustained oscillation of the extended wing at 150 Hz, powered by the
//     indirect flight muscles below flight power (they are neurally active in song, small-
//     amplitude vibration with a smaller stretch-activation role than flight: Chakravorty
//     et al. 2014 PLoS One 9:e90077) and gated by hg1, whose motoneuron is required for
//     sine song (Shirangi et al. 2013; TN1A drives it, Shirangi et al. 2016 Dev Cell
//     37:533). Its frequency is myogenic (IFM myosin mutations raise it: Chakravorty et al.
//     2014; 150 Hz is the male's, the female's Froude-scaled), and its amplitude follows
//     hg1 activation x power with the time constant of a Q = 2 ring at that frequency.
//   - A folded wing is disengaged from the thorax: no offset, ring or sine moves it.
//   - A song wing does not rotate at its reversals: it is a flat plate at the mid-stroke
//     angle of attack, so it sounds along the plate normal, the sine and the ring as two
//     carriers (fly_song_field.hpp); its aerodynamic force is neglected.
//
// Webots-free; fly_body_io.hpp applies the forces and the kinematic wing pose.

#include <algorithm>
#include <array>
#include <cmath>
#include <string>
#include <vector>

#include "fly_body.hpp"
#include "fly_muscles.hpp"

namespace nm_webots::fly {

inline constexpr double kPi = 3.14159265358979323846;
inline double deg(double d) { return d * kPi / 180.0; }

inline constexpr double kHoverPowerRealHz = 5.0;  // the power MNs' mean rate at hover, real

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
  // A at hover: 5 Hz real of the spike drive's 20 Hz-brain range (r17, header)
  double power_excitation = kHoverPowerRealHz / (20.0 * time_stretch());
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
  // Song mechanics (FlyWingMuscles::set_song): `vibration` marks a wing below flight power
  // (folded, extended or vibrating), without reversal rotation. `extension`: 0 folded, 1
  // extended 90 deg from the body axis (1 in flight). The sine: half amplitude ventral_rad
  // (= dorsal_rad) of the stroke at frequency_hz; the hinge's free ring: amplitude
  // ring_rad of the plate-normal motion at ring_hz; offset_*: the wing's present
  // displacement from its rest pose by the steering muscles and the ring. `powered`: the
  // sine or the ring above the vibration floor.
  bool vibration = false;
  double extension = 0.0;
  double ring_rad = 0.0, ring_hz = 0.0;
  double offset_stroke_rad = 0.0, offset_deviation_rad = 0.0;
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
  if (!w.powered || w.frequency_hz <= 0.0 || w.vibration)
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

// Kinematic pose of a wing that is not in flight (folded, extended or vibrating; song
// mechanics): the joint angles move from the folded rest (`folded`: the stroke, deviation
// and pitch DOF neutrals) to the extended pose (stroke 0, 90 deg from the body axis; no
// deviation; pronated to the mid-stroke angle of attack) by w.extension, are displaced by
// the steering offsets and the ring, and the stroke carries the sine at cycle fraction t.
inline WingPose folded_wing_pose(bool right) {
  const char *side = right ? "rw_" : "lw_";
  return {kDofs[dof_index(std::string(side) + "stroke")].neutral_rad,
          kDofs[dof_index(std::string(side) + "deviation")].neutral_rad,
          kDofs[dof_index(std::string(side) + "pitch")].neutral_rad};
}
inline WingPose rest_pose(const WingEnvelope &w, const WingPose &folded, double t) {
  const double e = std::clamp(w.extension, 0.0, 1.0);
  WingPose pose;
  pose.stroke = folded.stroke * (1.0 - e) + w.offset_stroke_rad;
  pose.deviation = folded.deviation * (1.0 - e) + w.offset_deviation_rad;
  pose.pitch_offset = folded.pitch_offset + e * (0.5 * kPi - w.aoa_down_rad - folded.pitch_offset);
  if (w.vibration && w.ventral_rad > 0.0)
    pose.stroke += w.ventral_rad * std::sin(2.0 * kPi * t);
  return pose;
}

// Song roles of the wing muscle classes (see the song mechanics at the top): extension
// (+ promotes, - folds); the static stroke and deviation offset of an extended wing per
// unit activation, before the compliance (the class's mean reversal shift in
// kFlightMuscles: (ventral - dorsal) / 2 forward, (ventral + dorsal) / 2 up, rad); and the
// hg1 gate of the sine.
struct SongRole {
  double extend = 0.0, stroke_rad = 0.0, deviation_rad = 0.0, sustain = 0.0;
};
inline const std::array<SongRole, kFlightMuscles.size()> &song_roles() {
  static const std::array<SongRole, kFlightMuscles.size()> roles = [] {
    std::array<SongRole, kFlightMuscles.size()> r{};
    for (std::size_t c = 0; c < kFlightMuscles.size(); ++c) {
      const auto &m = kFlightMuscles[c];
      const std::string name = m.name;
      if (name == "b2")  // the opener (Card & Dickinson 2008)
        r[c].extend = 1.0;
      else if (name == "iii1")  // the folder [E]; b1, b3, i2, iii3 are tonic in flight
        r[c].extend = -1.0;
      if (m.group == FlightGroup::steering) {
        r[c].stroke_rad = 0.5 * (m.d_amp_ventral_deg - m.d_amp_dorsal_deg) * kPi / 180.0;
        r[c].deviation_rad = 0.5 * (m.d_dev_ventral_deg + m.d_dev_dorsal_deg) * kPi / 180.0;
      }
      if (name == "hg1")
        r[c].sustain = 1.0;
    }
    return r;
  }();
  return roles;
}

// One axis of the extended wing's hinge resonator: displacement x = g + y about the
// equilibrium g set by the muscles, velocity v (rad, rad/s real).
struct HingeResonator {
  double y = 0.0, v = 0.0, g = 0.0;
  double x() const { return g + y; }
  // Move the equilibrium to g_new (x continuous) and advance dt_s of free damped motion
  // (exact for g held over the step; underdamped, zeta < 1).
  void step(double g_new, double omega0, double zeta, double dt_s) {
    y -= g_new - g;
    g = g_new;
    const double wd = omega0 * std::sqrt(1.0 - zeta * zeta),
                 decay = std::exp(-zeta * omega0 * dt_s);
    const double c = std::cos(wd * dt_s), s = std::sin(wd * dt_s);
    const double y1 = decay * (y * c + (v + zeta * omega0 * y) / wd * s);
    const double v1 = decay * (v * c - (omega0 * omega0 * y + zeta * omega0 * v) / wd * s);
    y = y1;
    v = v1;
  }
};
// Amplitude of the free ring of a resonator state (y, v) about its equilibrium.
inline double ring_amplitude(double y, double v, double omega0, double zeta) {
  const double wd = omega0 * std::sqrt(1.0 - zeta * zeta);
  return std::hypot(y, (v + zeta * omega0 * y) / wd);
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
    // Froude-similar bodies: the resonance goes as 1 / sqrt(length), like the beat
    const double froude =
        std::sqrt(kMotorBodies[1].length_ratio / kMotorBodies[male ? 1 : 0].length_ratio);
    song_hz_ = kSongResonanceHz * froude;
    pulse_hz_ = kPulseResonanceHz * froude;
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
    power_ = power_rate_ = 0.0;
    phase_ = 0.0;
    beat_ = false;
    extension_ = {};
    open_ = {};
    reset_song();
  }

  // Song mechanics on or off (see the top of this file); off by default.
  void set_song(bool on) {
    song_ = on;
    reset_song();
  }
  bool song() const { return song_; }
  double extension(bool right) const { return extension_[right ? 1 : 0]; }
  // Sine half amplitude and hinge ring amplitude (plate normal) of a wing below flight
  // power (rad); the plate-normal displacement of the ring about its equilibrium.
  double sine(bool right) const { return sine_[right ? 1 : 0]; }
  double ring(bool right) const {
    const auto s = static_cast<std::size_t>(right ? 1 : 0);
    return ring_amplitude(normal_y(s), normal_v(s), ring_omega0_[s], zeta());
  }
  double ring_displacement(bool right) const { return normal_y(right ? 1 : 0); }
  bool vibrating() const {
    if (!song_)
      return false;
    for (bool right : {false, true})
      if (!stroking(right) &&
          (sine(right) > kVibrationFloorRad || ring(right) > kVibrationFloorRad))
        return true;
    return false;
  }
  // Cycle fraction of the sine of a wing (song); flight uses phase().
  double song_phase(bool right) const { return song_phase_[right ? 1 : 0]; }

  std::size_t channels() const { return channels_.size(); }
  const HoverKinematics &hover() const { return hover_; }
  // The fly's own wingbeat: the wings engaged (both open on a beating thorax).
  bool flying() const { return stroking(false) || stroking(true); }
  // The thorax drive (IFM activation above the beat threshold, with hysteresis).
  bool thorax_beat() const { return beat_; }
  // A wing engaged with the beating thorax: strokes, makes lift and sound. Engagement is
  // bilateral (top of this file, r18b): both wings open, so both or neither stroke; a lone
  // open wing takes the song envelope.
  bool stroking(bool right) const {
    (void)right;
    return beat_ && extension_[0] >= kEngagedExtension && extension_[1] >= kEngagedExtension;
  }
  // The IFM activation A (0..1 of the 20 Hz range).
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
    power_ = power_rate_ = value;
    beat_ = power_ >= power_on();
  }
  // Set a wing's unfold state directly (probes and tests): open (latched, E = 1) or folded.
  void set_extension(bool right, bool open) {
    const auto s = static_cast<std::size_t>(right ? 1 : 0);
    open_[s] = open;
    extension_[s] = open ? 1.0 : 0.0;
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
        drive[side][c] = u;
        activation_[side][c] = activation_step(activation_[side][c], u, dt_model_ms, fast);
      }
    // IFM activation A: G&D 2006's power kinetics [M] as the Ca2+-like integrator [E], on a
    // causal rate estimate of the power MNs [D] (top of this file); one thorax, both wings
    const double u_power = power_count ? power_drive / power_count : 0.0;
    const double dt_real_ms = std::max(0.0, dt_model_ms) / time_stretch();
    power_rate_ = u_power + (power_rate_ - u_power) * std::exp(-dt_real_ms / kPowerRateTauMs);
    power_ = activation_step(power_, power_rate_, dt_model_ms, {442.0, 1790.0});
    if (!beat_ && power_ >= power_on())
      beat_ = true;
    else if (beat_ && power_ < power_off())
      beat_ = false;
    unfold_step(dt_model_ms);
    if (beat_) {  // the thorax's beat phase (shared by both wings)
      phase_ += dt_model_ms * 1e-3 * thorax_frequency_hz() / time_stretch();
      phase_ -= std::floor(phase_);
    }
    if (song_)
      song_step(drive, dt_model_ms);
  }

  // Mechanical power relative to hover (Gordon & Dickinson 2006: linear in MN rate,
  // 3 -> 9 Hz = 1.7x).
  // G&D's relation is in real Hz: the mean power-MN rate is 20 u x time_stretch() real (r17).
  double power_ratio() const {
    const auto rel = [](double real_hz) { return 0.65 + 0.1167 * real_hz; };
    const double full_real_hz = kPowerFullModelHz * time_stretch();
    return rel(full_real_hz * power_) / rel(full_real_hz * hover_.power_excitation);
  }

  // The flight envelope of an engaged wing; any other wing the song mechanics' envelope
  // (when on), else an unpowered wing at its own extension.
  WingEnvelope envelope(bool right) const {
    return stroking(right) || !song_ ? flight_envelope(right) : song_envelope(right);
  }

  WingEnvelope flight_envelope(bool right) const {
    WingEnvelope w;
    w.downstroke_fraction = hover_.downstroke_fraction;
    w.rotation_sharpness = hover_.rotation_sharpness;
    w.powered = stroking(right);
    if (!w.powered) {  // not engaged (clutch, or one wing alone): no stroke, no lift
      w.extension = extension_[right ? 1 : 0];
      return w;
    }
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
    w.extension = 1.0;
    return w;
  }

  // A wing below flight power, from its own side's muscles (song mechanics).
  WingEnvelope song_envelope(bool right) const {
    const auto s = static_cast<std::size_t>(right ? 1 : 0);
    WingEnvelope w;
    w.vibration = true;
    w.extension = extension_[s];
    w.downstroke_fraction = 0.5;
    w.aoa_down_rad = w.aoa_up_rad = deg(hover_.aoa_mid_deg);
    w.offset_stroke_rad = hinge_[s][0].x();
    w.offset_deviation_rad = hinge_[s][1].x();
    w.ventral_rad = w.dorsal_rad = sine_[s];
    w.frequency_hz = omega0_[s] / (2.0 * kPi);
    w.ring_rad = ring(right);
    w.ring_hz = ring_omega0_[s] / (2.0 * kPi) * std::sqrt(1.0 - zeta() * zeta());
    w.powered = w.ventral_rad > kVibrationFloorRad || w.ring_rad > kVibrationFloorRad;
    return w;
  }

  // Thorax drive thresholds on A: on at a mean power-MN rate of 2.2 Hz, off below 1.2 Hz,
  // REAL fly rates [D from M: Iyengar & Wu 2014, Lee et al. 2019; top of this file]. The
  // spike drive's power scale is u = 1 at kPowerFullModelHz in model (brain) time
  // (fly_mn_rate_drive.hpp), and a real rate is the model rate x time_stretch().
  static constexpr double kPowerFullModelHz = 20.0;
  static constexpr double kPowerOnRealHz = 2.2;
  static constexpr double kPowerOffRealHz = 1.2;
  // The power-MN rate estimate's window (real ms) [D]: about ten spikes of the 24 power MNs
  // at the ON rate, short against the 0.442 s rise it feeds.
  static constexpr double kPowerRateTauMs = 200.0;
  static double power_on() { return kPowerOnRealHz / time_stretch() / kPowerFullModelHz; }
  static double power_off() { return kPowerOffRealHz / time_stretch() / kPowerFullModelHz; }
  // Unfold state (see the top of this file): engaged at E >= 0.9 [D]; the bistable hinge
  // switches when opener and folder activations differ by kLatchMargin (a tenth of the
  // range of activation, more than one isolated twitch gives (about 0.08), so a single spike
  // never switches it and a burst of two or more spikes in successive frames does) [D];
  // open tau 4.8 ms [D from M, Card & Dickinson 2008], fold tau 50 ms [E] (real ms).
  static constexpr double kEngagedExtension = 0.9;
  static constexpr double kLatchMargin = 0.1;
  static constexpr double kOpenTauMs = 4.8;
  static constexpr double kFoldTauMs = 50.0;
  // The sine's power gate (song): the sine amplitude grows with A up to the thorax drive's
  // ON threshold and is full there [E] (the former law's form, full at the beat threshold).
  // Song mechanics constants (estimates unless cited at the top of this file).
  static constexpr double kSongResonanceHz = 150.0;          // the male's sine carrier
  static constexpr double kPulseResonanceHz = 240.0;         // the male's hinge (pulses)
  static constexpr double kTwitchRiseMs = 1.0;               // real ms, steering force
  static constexpr double kTwitchDecayMs = 4.0;              // real ms
  static constexpr double kSongQ = 2.0;                      // a free ring loses 80 % per cycle
  static constexpr double kSongCompliance = 4.0;             // offset per flight reversal shift
  static constexpr double kSineAmpRad = 15.0 * kPi / 180.0;  // full hg1 x power
  static constexpr double kVibrationFloorRad = 0.1 * kPi / 180.0;
  static constexpr double zeta() { return 0.5 / kSongQ; }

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
  double power_rate_ = 0.0;  // causal rate estimate of the power MNs (excitation units)
  double phase_ = 0.0;
  bool beat_ = false;               // thorax drive on (A with hysteresis)
  std::array<bool, 2> open_{};      // the bistable hinge's state per wing
  // song mechanics
  bool song_ = false;
  double song_hz_ =
      kSongResonanceHz * std::sqrt(kMotorBodies[1].length_ratio / kMotorBodies[0].length_ratio);
  double pulse_hz_ =
      kPulseResonanceHz * std::sqrt(kMotorBodies[1].length_ratio / kMotorBodies[0].length_ratio);
  std::array<double, 2> extension_{}, sine_{}, omega0_{}, ring_omega0_{}, song_phase_{};
  std::array<std::array<double, kFlightMuscles.size()>, 2> twitch_{};  // phasic force
  std::array<std::array<HingeResonator, 2>, 2> hinge_{};  // [side][stroke, deviation]

  void reset_song() {
    sine_ = {};
    omega0_.fill(2.0 * kPi * song_hz_);
    ring_omega0_.fill(2.0 * kPi * pulse_hz_);
    song_phase_ = {};
    hinge_ = {};
    for (auto &side : twitch_)
      side.fill(0.0);
  }
  // The ring along the plate normal (the stroke at the mid-stroke angle of attack and the
  // deviation, the axes of fly_song_field.hpp's vibrating wing).
  double normal_y(std::size_t s) const {
    const double a = deg(hover_.aoa_mid_deg);
    return hinge_[s][1].y * std::cos(a) - hinge_[s][0].y * std::sin(a);
  }
  double normal_v(std::size_t s) const {
    const double a = deg(hover_.aoa_mid_deg);
    return hinge_[s][1].v * std::cos(a) - hinge_[s][0].v * std::sin(a);
  }

  // The thorax's beat frequency (the left wing's flight envelope as if engaged: power and
  // the left tension muscles; both wings share one thorax).
  double thorax_frequency_hz() const {
    const auto &a = activation_[0];
    double tension = 0.0;
    for (std::size_t c = 0; c < kFlightMuscles.size(); ++c)
      if (kFlightMuscles[c].group != FlightGroup::power)
        tension +=
            (a[c] - kFlightMuscles[c].hover_activation) * kFlightMuscles[c].d_frequency_frac;
    const double k = std::cbrt(std::max(0.0, power_ratio()));
    return hover_.frequency_hz * std::sqrt(k) * std::max(0.5, 1.0 + tension);
  }

  // One step of each wing's unfold state (top of this file): the bistable hinge switches
  // on the opener (b2) and folder (iii1) activations, then E relaxes towards it.
  void unfold_step(double dt_model_ms) {
    const double dt_s = std::max(0.0, dt_model_ms) * 1e-3 / time_stretch();
    const auto &roles = song_roles();
    for (std::size_t s = 0; s < 2; ++s) {
      double open = 0.0, fold = 0.0;
      for (std::size_t c = 0; c < kFlightMuscles.size(); ++c) {
        if (roles[c].extend > 0.0)
          open += roles[c].extend * activation_[s][c];
        else if (roles[c].extend < 0.0)
          fold -= roles[c].extend * activation_[s][c];
      }
      if (open - fold >= kLatchMargin)
        open_[s] = true;
      else if (fold - open >= kLatchMargin)
        open_[s] = false;
      const double target = open_[s] ? 1.0 : 0.0;
      const double tau_s = (target > extension_[s] ? kOpenTauMs : kFoldTauMs) * 1e-3;
      extension_[s] = target + (extension_[s] - target) * std::exp(-dt_s / tau_s);
    }
  }

  // One step of each wing's hinge resonator and sine (song mechanics).
  // drive: each side's mean excitation per flight class this step.
  void song_step(const std::array<std::array<double, kFlightMuscles.size()>, 2> &drive,
                 double dt_model_ms) {
    const double dt_s = std::max(0.0, dt_model_ms) * 1e-3 / time_stretch();
    const auto &roles = song_roles();
    for (std::size_t s = 0; s < 2; ++s) {
      double stroke = 0.0, deviation = 0.0, sustain = 0.0, tension = 0.0;
      for (std::size_t c = 0; c < kFlightMuscles.size(); ++c) {
        const double a = activation_[s][c];
        const bool phasic =
            kFlightMuscles[c].group != FlightGroup::power && !kFlightMuscles[c].tonic;
        if (phasic)
          twitch_[s][c] = activation_step(twitch_[s][c], drive[s][c], dt_model_ms,
                                          {kTwitchRiseMs, kTwitchDecayMs});
        const double f = phasic ? twitch_[s][c] : a;  // the force at the hinge
        stroke += roles[c].stroke_rad * f;
        deviation += roles[c].deviation_rad * f;
        sustain += roles[c].sustain * a;
        tension += a * kFlightMuscles[c].d_frequency_frac;
      }
      if (stroking(s == 1)) {  // an engaged wing flies: flight overrides song on it
        sine_[s] = 0.0;
        hinge_[s] = {};
        continue;
      }
      const double e = extension_[s];
      const double engaged = e * e * (3.0 - 2.0 * e);  // a folded wing is disengaged
      const double stiffening = std::max(0.5, 1.0 + tension);
      const double omega0 = 2.0 * kPi * song_hz_ * stiffening;
      const double hinge_omega0 = 2.0 * kPi * pulse_hz_ * stiffening;
      omega0_[s] = omega0;
      ring_omega0_[s] = hinge_omega0;
      hinge_[s][0].step(engaged * kSongCompliance * stroke, hinge_omega0, zeta(), dt_s);
      hinge_[s][1].step(engaged * kSongCompliance * deviation, hinge_omega0, zeta(), dt_s);
      const double target_sine = kSineAmpRad * engaged * std::clamp(sustain, 0.0, 1.0) *
                                 std::clamp(power_ / power_on(), 0.0, 1.0);
      const double ring_s = 1.0 / (zeta() * omega0);  // a Q = 2 ring's amplitude time
      sine_[s] = target_sine + (sine_[s] - target_sine) * std::exp(-dt_s / ring_s);
      song_phase_[s] += dt_s * omega0 / (2.0 * kPi);
      song_phase_[s] -= std::floor(song_phase_[s]);
    }
  }
};

}  // namespace nm_webots::fly
