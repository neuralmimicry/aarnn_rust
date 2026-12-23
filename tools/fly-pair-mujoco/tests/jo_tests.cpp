// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Johnston's organ, r17 (vendor/se/fly_senses.hpp jo_rate, LOCAL_CHANGES.md). Standalone: no
// MuJoCo. FlySenses with the JO channels of both antennae, driven by hand-made inputs:
//   A. Static deflection: with the upright rest gravity as the zero, an upright fly at rest
//      drives neither C nor E; without it (the pre-r17 gravity-free zero) E fires tonically.
//      A ceiling, a wall head-down and a wall side-on deflect the arista above the C/E
//      threshold (0.3 deg); head-up on a wall changes gravity almost across the push axis and
//      gives only a weak E response (printed).
//   B. A/B sound sensitivity at the best frequency: the population (mean of the two members)
//      is at 5 % of its maximum in the low member at 0.06 mm/s, half at 1 mm/s and 90 % at
//      3 mm/s at onset; the saturation knob (NM_FLY_JO_SAT_MM_S) scales it.
//   C. A/B phasic adaptation: a sustained tone settles at 1 - 0.5 = half the onset response
//      with tau 20 ms (the 1/e point of the decay), and recovers in silence.
//   D. Own wingbeat: no A/B vibration drive while the own wings do not stroke (beating off),
//      whatever the IFM activation.
//   g++ -std=c++20 -O2 -Wall -Wextra -I.. -I../vendor/se jo_tests.cpp -o jo_tests
// Exits non-zero on a failed check.

#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <string>
#include <vector>

#include "fly_senses.hpp"

using namespace nm_webots::fly;

namespace {

int failures = 0;

void check(bool ok, const std::string &what) {
  std::printf("  [%s] %s\n", ok ? "ok" : "FAIL", what.c_str());
  if (!ok)
    ++failures;
}

std::vector<std::string> jo_labels() {
  std::vector<std::string> l;
  for (const char *side : {"lant", "rant"}) {
    for (const char *zone : {"a", "b", "c", "e"})
      for (int k = 0; k < 2; ++k)
        l.push_back(std::string("dros_s_jo_") + side + "_" + zone + "_" + std::to_string(k));
    l.push_back(std::string("dros_s_jo_") + side + "_d");
    l.push_back(std::string("dros_s_jo_") + side + "_f");
  }
  return l;
}

double rate(const FlySenses &s, const std::string &label) {
  for (const auto &c : s.channels())
    if (c.label == label)
      return c.rate;
  return -1.0;
}

// head-frame gravity of a fly whose thorax is rotated by `pitch_deg` about the head's y axis
// from the upright rest pose (whose head-frame gravity is g0)
std::array<double, 3> pitched(const std::array<double, 3> &g0, double pitch_deg) {
  const double a = pitch_deg * kDegToRad, c = std::cos(a), s = std::sin(a);
  return {c * g0[0] + s * g0[2], g0[1], -s * g0[0] + c * g0[2]};
}

// ... and rotated by `roll_deg` about the head's x axis
std::array<double, 3> rolled(const std::array<double, 3> &g0, double roll_deg) {
  const double a = roll_deg * kDegToRad, c = std::cos(a), s = std::sin(a);
  return {g0[0], c * g0[1] - s * g0[2], s * g0[1] + c * g0[2]};
}

FlySenseInput still(const std::array<double, 3> &g) {
  FlySenseInput in;
  in.dt_model_ms = 2.0;
  in.gravity_head = g;
  return in;
}

void run(FlySenses &s, FlySenseInput in, double real_ms) {
  const double frame_real_ms = in.dt_model_ms / time_stretch();
  for (double t = 0.0; t < real_ms; t += frame_real_ms)
    s.update(in);
}

void test_static() {
  std::printf("\nA. static deflection (C/E thresholds 0.3 / 1.5 deg)\n");
  // the neutral head is pitched a little against the thorax: a representative rest gravity
  const std::array<double, 3> g0 = {0.17, 0.0, -0.985};
  FlySenses up, old;
  up.configure(jo_labels(), false);
  old.configure(jo_labels(), false);
  up.set_upright_gravity(g0);
  run(up, still(g0), 300.0);
  run(old, still(g0), 300.0);
  const double e_up = rate(up, "dros_s_jo_lant_e_0"), c_up = rate(up, "dros_s_jo_lant_c_0");
  const double e_old = rate(old, "dros_s_jo_lant_e_0"), c_old = rate(old, "dros_s_jo_lant_c_0");
  std::printf("  upright at rest: E0 %.2f C0 %.2f Hz (r17 zero); E0 %.2f C0 %.2f Hz (gravity-free zero)\n",
              e_up, c_up, e_old, c_old);
  check(e_up < 1.0 && c_up < 1.0, "an upright fly at rest drives neither C nor E");
  check(e_old > 50.0 || c_old > 50.0, "the gravity-free zero drove C or E tonically (the r16 behaviour)");
  // Orientations (head frame, x forward, z up): pitch +90 = head up on a wall (gravity toward
  // the tail), -90 = head down, roll +-90 = side-on on a wall, 180 = on the ceiling. The push
  // axis of the left funiculus is (0.654, 0.191, 0.732): forward and up, so head-up on a wall
  // changes gravity almost across it (about -0.16 deg, below the 0.3 deg threshold: a weak
  // E response, printed, not checked); every other orientation is above threshold.
  struct Pose {
    const char *name;
    bool roll;
    double deg;
    bool checked;
  };
  for (const Pose &p : {Pose{"wall, head up", false, 90.0, false}, Pose{"wall, head down", false, -90.0, true},
                        Pose{"wall, side-on (roll +90)", true, 90.0, true},
                        Pose{"wall, side-on (roll -90)", true, -90.0, true},
                        Pose{"ceiling", false, 180.0, true}}) {
    FlySenses s;
    s.configure(jo_labels(), false);
    s.set_upright_gravity(g0);
    run(s, still(p.roll ? rolled(g0, p.deg) : pitched(g0, p.deg)), 300.0);
    double best = 0.0;
    for (const char *ch : {"dros_s_jo_lant_c_0", "dros_s_jo_lant_e_0", "dros_s_jo_rant_c_0",
                           "dros_s_jo_rant_e_0"})
      best = std::max(best, rate(s, ch));
    std::printf("  %-26s C0 %5.1f / E0 %5.1f Hz left, C0 %5.1f / E0 %5.1f right\n", p.name,
                rate(s, "dros_s_jo_lant_c_0"), rate(s, "dros_s_jo_lant_e_0"),
                rate(s, "dros_s_jo_rant_c_0"), rate(s, "dros_s_jo_rant_e_0"));
    if (p.checked)
      check(best > 50.0, std::string("graviception, ") + p.name + ": C or E above threshold");
  }
}

// onset population response of zone A (both members of the left antenna) to a tone
double onset_a(double mm_s, double hz = 350.0) {
  FlySenses s;
  s.configure(jo_labels(), false);
  FlySenseInput in = still({0.0, 0.0, -1.0});
  run(s, in, 200.0);  // silence: adaptation at rest
  in.sound_mm_s[0][0] = mm_s;
  in.sound_hz[0][0] = hz;
  s.update(in);
  return 0.5 * (rate(s, "dros_s_jo_lant_a_0") + rate(s, "dros_s_jo_lant_a_1")) / 200.0;
}

void test_sensitivity() {
  std::printf("\nB. A/B sensitivity at the best frequency (onset, fraction of r_max)\n");
  for (double v : {0.06, 0.25, 1.0, 3.0, 11.0})
    std::printf("  %.2f mm/s: population %.3f\n", v, onset_a(v));
  FlySenses lo;
  lo.configure(jo_labels(), false);
  double low_member = 0.0;
  {
    FlySenseInput in = still({0.0, 0.0, -1.0});
    run(lo, in, 200.0);
    in.sound_mm_s[0][0] = 0.06;
    in.sound_hz[0][0] = 350.0;
    lo.update(in);
    low_member = rate(lo, "dros_s_jo_lant_a_0") / 200.0;
  }
  std::printf("  low member at 0.06 mm/s: %.3f\n", low_member);
  check(std::abs(low_member - 0.05) < 0.01, "the low member responds at 5 % of its maximum at 0.06 mm/s");
  check(std::abs(onset_a(1.0) - 0.5) < 0.02, "the population is at half its maximum at 1 mm/s");
  check(std::abs(onset_a(3.0) - 0.9) < 0.03, "the population is at 90 % at 3 mm/s");
}

void test_adaptation() {
  std::printf("\nC. A/B phasic adaptation (tau %.0f ms, fraction %.2f)\n", 1e3 * jo_ab_adapt_tau_s(),
              kJoAbAdaptFraction);
  FlySenses s;
  s.configure(jo_labels(), false);
  FlySenseInput in = still({0.0, 0.0, -1.0});
  run(s, in, 200.0);
  in.sound_mm_s[0][0] = 3.0;
  in.sound_hz[0][0] = 350.0;
  const double frame_real_ms = in.dt_model_ms / time_stretch();
  double onset = -1.0, t_e = -1.0, steady = 0.0, t = 0.0;
  std::vector<double> r;
  for (; t < 300.0; t += frame_real_ms) {
    s.update(in);
    r.push_back(rate(s, "dros_s_jo_lant_a_1"));
  }
  onset = r.front();
  steady = r.back();
  const double target = steady + (onset - steady) / std::exp(1.0);
  for (std::size_t i = 0; i < r.size(); ++i)
    if (r[i] <= target) {
      t_e = static_cast<double>(i) * frame_real_ms;
      break;
    }
  std::printf("  3 mm/s tone: onset %.1f Hz, steady %.1f Hz (%.2f of onset), 1/e decay at %.1f ms real\n",
              onset, steady, steady / onset, t_e);
  check(std::abs(steady / onset - (1.0 - kJoAbAdaptFraction)) < 0.02,
        "a sustained tone settles at (1 - fraction) of its onset response");
  check(std::abs(t_e - 1e3 * jo_ab_adapt_tau_s()) < 2.0, "the decay's 1/e point is at tau");
  in.sound_mm_s[0][0] = 0.0;
  run(s, in, 200.0);
  in.sound_mm_s[0][0] = 3.0;
  s.update(in);
  check(std::abs(rate(s, "dros_s_jo_lant_a_1") - onset) < 0.02 * onset,
        "after 200 ms of silence the onset response is back");
}

void test_own_beat() {
  std::printf("\nD. own wingbeat\n");
  FlySenses s;
  s.configure(jo_labels(), false);
  FlySenseInput in = still({0.0, 0.0, -1.0});
  in.beating = false;  // wings not stroking (FlyWings::flying() off)...
  in.wing_power = 1.0; // ...whatever the IFM activation
  run(s, in, 200.0);
  const double off = rate(s, "dros_s_jo_lant_a_0") + rate(s, "dros_s_jo_lant_b_0");
  in.beating = true;
  run(s, in, 200.0);
  const double on = rate(s, "dros_s_jo_lant_a_0") + rate(s, "dros_s_jo_lant_b_0");
  std::printf("  A0 + B0: %.1f Hz without a wing stroking, %.1f Hz while the own wings stroke\n", off, on);
  check(off == 0.0, "no own-wingbeat drive while no wing strokes");
  check(on > 50.0, "the own wingbeat drives A/B in flight");
}

}  // namespace

int main() {
  test_static();
  test_sensitivity();
  test_adaptation();
  test_own_beat();
  std::printf("\n%d failed checks\n", failures);
  return failures ? 1 : 0;
}
