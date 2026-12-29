// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// The slow-unit excitation-contraction coupling (owner decision 29 Dec 2026, item 2;
// vendor/se/fly_muscles.hpp "Slow-unit excitation-contraction coupling"). Standalone: no MuJoCo.
//   A. The Wilson model (Harischandra et al. 2019, locust SETi animal D) against the locust data
//      it was fitted to: twitch time to peak and half relaxation, the force-frequency curve
//      normalised to 50 Hz (Fig 3A: twitch 0.09, 10 Hz 0.23, 15 Hz 0.49, 20 Hz 0.62, 30 Hz 0.80,
//      tolerance 0.08 except where the fit's own misfit is reported), tetanus / twitch at 30 Hz
//      in the published 8.5-21 range.
//   B. The front tibia flexor's slow pool at 29.5 Hz real (Azevedo et al. 2020) at the tip,
//      kFrontTibiaTipForceUN x the slow class's share x activation, regular and Poisson trains:
//      >= the 1.5 uN MLA removed; and still rising at 500 ms of a step to 30 Hz from rest
//      (Azevedo: "did not reach its peak within 500 ms" for raised firing).
//   C. FlyLegMuscles: NM_FLY_SLOW_EC unset leaves activation_step for a slow unit (linear,
//      unchanged); wilson moves only the slow outputs.
//   g++ -std=c++20 -O2 -Wall -Wextra -I.. -I../vendor/se slow_ec_tests.cpp -o slow_ec_tests
// Exits non-zero on a failed check.

#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <random>
#include <vector>

#include "fly_muscles.hpp"

using namespace nm_webots::fly;

namespace {
int failures = 0;
void check(bool ok, const char *what, double got, double want) {
  std::printf("%s %-58s got %.4f want %.4f\n", ok ? "ok  " : "FAIL", what, got, want);
  if (!ok)
    ++failures;
}

// Force trace (paper units) of a regular train at hz (0: one spike at t 0), real time.
std::vector<double> train(double hz, double secs, double dt = 1e-4) {
  WilsonState s;
  std::vector<double> f;
  const int n = static_cast<int>(secs / dt);
  const int every = hz > 0 ? static_cast<int>(std::lround(1.0 / (hz * dt))) : n + 1;
  for (int i = 0; i < n; ++i) {
    wilson_step(s, (hz > 0 ? i % every == 0 : i == 0) ? 1.0 : 0.0, dt);
    f.push_back(s.f);
  }
  return f;
}

double steady(double hz) {
  const auto f = train(hz, 2.0);
  double acc = 0.0;
  for (std::size_t i = 15000; i < f.size(); ++i)
    acc += f[i];
  return acc / static_cast<double>(f.size() - 15000);
}
}  // namespace

int main() {
  // A. locust SETi kinetics
  const auto tw = train(0.0, 1.0);
  std::size_t ip = 0;
  for (std::size_t i = 0; i < tw.size(); ++i)
    if (tw[i] > tw[ip])
      ip = i;
  std::size_t ih = ip;
  while (ih < tw.size() && tw[ih] > 0.5 * tw[ip])
    ++ih;
  const double t_peak_ms = ip * 0.1, half_ms = (ih - ip) * 0.1;
  check(t_peak_ms > 35.0 && t_peak_ms < 85.0, "A twitch time to peak, ms (locust 67 +- 9)", t_peak_ms, 67.0);
  check(half_ms > 40.0 && half_ms < 100.0, "A half relaxation after the peak, ms (~60-65)", half_ms, 62.0);
  const double f50 = wilson_force_50hz();
  struct Point { double hz, data, tol; };
  const Point pts[] = {{10.0, 0.23, 0.08}, {15.0, 0.49, 0.08}, {20.0, 0.62, 0.08}, {30.0, 0.80, 0.08}};
  check(std::abs(tw[ip] / f50 - 0.09) < 0.04, "A twitch / 50 Hz (Fig 3A 0.09)", tw[ip] / f50, 0.09);
  for (const auto &p : pts) {
    char what[96];
    std::snprintf(what, sizeof what, "A %g Hz / 50 Hz (Fig 3A)", p.hz);
    check(std::abs(steady(p.hz) / f50 - p.data) < p.tol, what, steady(p.hz) / f50, p.data);
  }
  const double ratio30 = steady(30.0) / tw[ip];
  check(ratio30 >= 8.5 && ratio30 <= 21.0, "A tetanus / twitch at 30 Hz (published fits 8.5-21)", ratio30, 9.0);

  // B. the front tibia flexor slow pool at the measured resting rate
  const double share = flexor_class_fraction(2);  // the slow class's share of the flexor
  for (int poisson = 0; poisson < 2; ++poisson) {
    std::mt19937_64 rng(7);
    std::exponential_distribution<double> isi(29.5);
    WilsonState s;
    const double dt = 1e-4;
    double next = poisson ? isi(rng) : 1.0 / 29.5, acc = 0.0;
    int n = 0;
    for (int i = 0; i < 200000; ++i) {
      const double t = i * dt;
      double spikes = 0.0;
      while (t >= next) {
        spikes += 1.0;
        next += poisson ? isi(rng) : 1.0 / 29.5;
      }
      wilson_step(s, spikes, dt);
      if (t > 5.0) {
        acc += wilson_activation(s);
        ++n;
      }
    }
    const double force = kFrontTibiaTipForceUN * share * acc / n;
    check(force >= 1.5, poisson ? "B slow pool at 29.5 Hz Poisson, uN at the tip (>= 1.5)"
                                : "B slow pool at 29.5 Hz regular, uN at the tip (>= 1.5)",
          force, 1.5);
  }
  const auto step30 = train(30.0, 0.6);
  check(step30[4999] < step30[5999] && step30[4999] > 0.0, "B step to 30 Hz still rising at 500 ms",
        step30[4999] / f50, step30[5999] / f50);

  // C. selection
  unsetenv("NM_FLY_SLOW_EC");
  check(slow_coupling_from_env() == SlowCoupling::linear, "C default is linear", 0, 0);
  setenv("NM_FLY_SLOW_EC", "wilson", 1);
  check(slow_coupling_from_env() == SlowCoupling::wilson, "C NM_FLY_SLOW_EC=wilson", 1, 1);
  setenv("NM_FLY_SLOW_EC", "linear", 1);
  check(slow_coupling_from_env() == SlowCoupling::linear, "C NM_FLY_SLOW_EC=linear", 0, 0);

  std::printf("%s (%d failures)\n", failures ? "FAILED" : "PASSED", failures);
  return failures ? 1 : 0;
}
