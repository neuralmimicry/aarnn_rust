// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Per-afferent spike trains (vendor/se/fly_senses.hpp AfferentTrains, LOCAL_CHANGES.md).
// Standalone: no MuJoCo.
//   A. The renewal train alone, at constant rates of 5 to 420 Hz (real): its mean rate is the
//      channel's rate (the dead-time correction), no interval is shorter than the dead time,
//      the interval CV is that of a dead-time Poisson process (1 - r tau), and with the
//      network's 2 ms model frames (0.71 real ms) no spike is lost to the one-bit frame.
//   B. FlySenses with one label per afferent (`<channel>@<cell id>`, the importer's
//      io.afferent_inputs), 200 Or67d afferents at their spontaneous rate: every label
//      resolves to its channel and all but the first share its transduction; each afferent
//      fires at the channel's rate; pairs of afferents coincide in a frame no more than
//      chance (independent timing), where the phase accumulator of a shared channel would
//      put every afferent on one train; the trains repeat exactly for the same labels and
//      seed and differ for another seed.
//   g++ -std=c++20 -O2 -Wall -Wextra -I.. -I../vendor/se afferent_trains_tests.cpp -o afferent_trains_tests
// Exits non-zero on a failed check.

#include <cmath>
#include <cstdio>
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

void test_renewal_alone() {
  std::printf("A. renewal train alone (dead time %.2f real ms)\n", kAfferentDeadTimeMs);
  const double tau = kAfferentDeadTimeMs * 1e-3;
  // the world's basic step (0.0625 model ms) in real seconds
  const double dt = real_seconds(0.0625);
  const int steps_per_frame = 32;
  for (double r : {5.0, 50.0, 150.0, 300.0, 420.0}) {
    SenseChannel ch;
    ch.label = "test@" + std::to_string(static_cast<int>(r));
    ch.rng = label_hash64(ch.label);
    ch.budget = FlySenses::exp1(ch.rng);
    const double t_end = std::max(20.0, 10000.0 / r);  // >= 10,000 spikes
    std::vector<double> isi;
    double t = 0.0, last = -1.0;
    std::uint64_t spikes = 0, frames_with = 0;
    long step = 0;
    bool in_frame = false;
    while (t < t_end) {
      const std::uint64_t before = ch.count;
      FlySenses::renewal_step(ch, r, dt);
      t += dt;
      if (ch.count != before) {
        ++spikes;
        in_frame = true;
        if (last >= 0.0)
          isi.push_back(t - last);
        last = t;
      }
      if (++step % steps_per_frame == 0) {
        frames_with += in_frame;
        in_frame = false;
      }
    }
    double mean = 0.0, min_isi = 1e9;
    for (double x : isi) {
      mean += x;
      min_isi = std::min(min_isi, x);
    }
    mean /= static_cast<double>(isi.size());
    double var = 0.0;
    for (double x : isi)
      var += (x - mean) * (x - mean);
    const double cv = std::sqrt(var / static_cast<double>(isi.size())) / mean;
    const double rate = static_cast<double>(spikes) / t;
    const double cv_expected = 1.0 - r * tau;
    std::printf("  r %5.0f Hz: measured %7.2f Hz, min ISI %.3f ms, CV %.3f (dead-time Poisson %.3f), "
                "frames with a spike %llu of %llu spikes\n",
                r, rate, min_isi * 1e3, cv, cv_expected, static_cast<unsigned long long>(frames_with),
                static_cast<unsigned long long>(spikes));
    check(std::fabs(rate / r - 1.0) < 0.03, "mean rate within 3 % of " + std::to_string(r) + " Hz");
    check(min_isi >= tau - 1.5 * dt, "no interval shorter than the dead time");
    check(std::fabs(cv - cv_expected) < 0.05, "interval CV of a dead-time Poisson process");
    check(frames_with == spikes, "no frame holds two spikes (dead time > frame)");
  }
}

std::vector<std::string> afferent_labels(int n, int first_id) {
  std::vector<std::string> l;
  for (int i = 0; i < n; ++i)
    l.push_back("dros_s_orn_lant_or67d_0@" + std::to_string(first_id + 7 * i));
  return l;
}

// Frames (2 model ms) of every channel for `seconds` of real time at rest (spontaneous rate).
std::vector<std::vector<unsigned char>> run(FlySenses &s, double seconds) {
  FlySenseInput in;
  in.dt_model_ms = 0.0625;
  std::vector<std::vector<unsigned char>> frames;
  const long n_frames = std::lround(seconds / real_seconds(2.0));
  std::vector<unsigned char> f;
  for (long k = 0; k < n_frames; ++k) {
    for (int i = 0; i < 32; ++i)
      s.update(in);
    s.take(f);
    frames.push_back(f);
  }
  return frames;
}

void test_population() {
  std::printf("B. 200 per-afferent Or67d labels at rest\n");
  const int n = 200;
  const auto labels = afferent_labels(n, 1000);
  FlySenses s;
  s.set_afferent_trains(AfferentTrains::renewal, 7);
  s.configure(labels, false);
  check(s.mapped() == labels.size(), "every per-afferent label resolves to its channel");
  check(s.followers() == static_cast<std::size_t>(n - 1), "all but the first share its transduction");
  bool leaders = true;
  for (std::size_t i = 1; i < s.channels().size(); ++i)
    leaders &= s.channels()[i].leader == 0 && s.channels()[i].organ == Organ::orn;
  check(leaders && s.channels()[0].leader == -1, "the first label transduces, the others follow it");
  const double seconds = 60.0;
  const auto frames = run(s, seconds);
  const double r_spont = s.channels()[0].r_spont;
  double total = 0.0;
  std::vector<double> per(n, 0.0);
  for (const auto &f : frames)
    for (int i = 0; i < n; ++i)
      per[static_cast<std::size_t>(i)] += f[static_cast<std::size_t>(i)];
  for (double x : per)
    total += x;
  const double mean_rate = total / n / seconds;
  double lo = 1e9, hi = 0.0;
  for (double x : per) {
    lo = std::min(lo, x / seconds);
    hi = std::max(hi, x / seconds);
  }
  std::printf("  spontaneous %.1f Hz: population mean %.2f Hz per afferent (range %.2f-%.2f)\n",
              r_spont, mean_rate, lo, hi);
  check(std::fabs(mean_rate / r_spont - 1.0) < 0.03, "each afferent fires at the channel's rate");
  // coincidences of afferent pairs within one frame, against chance (p_i p_j per frame)
  double obs = 0.0, expect = 0.0;
  const double nf = static_cast<double>(frames.size());
  for (int i = 0; i < n; i += 5)
    for (int j = i + 1; j < n; j += 5) {
      double both = 0.0;
      for (const auto &f : frames)
        both += f[static_cast<std::size_t>(i)] && f[static_cast<std::size_t>(j)];
      obs += both;
      expect += per[static_cast<std::size_t>(i)] * per[static_cast<std::size_t>(j)] / nf;
    }
  std::printf("  pair coincidences in a frame: %.0f observed, %.1f by chance (ratio %.2f); one "
              "shared train would give %.0f\n",
              obs, expect, obs / expect, total / n * (n / 5) * (n / 5 - 1) / 2.0);
  check(obs / expect > 0.8 && obs / expect < 1.2, "afferents are independent (coincidence at chance)");
  // reproducible from the labels and the seed
  FlySenses again, other;
  again.set_afferent_trains(AfferentTrains::renewal, 7);
  again.configure(labels, false);
  other.set_afferent_trains(AfferentTrains::renewal, 8);
  other.configure(labels, false);
  const auto f_again = run(again, 5.0), f_other = run(other, 5.0);
  bool same = true, differs = false;
  for (std::size_t k = 0; k < f_again.size(); ++k) {
    same &= f_again[k] == frames[k];
    differs |= f_other[k] != frames[k];
  }
  check(same, "the same labels and seed give the same trains");
  check(differs, "another seed gives other trains");
  // the original encoder still works on per-afferent labels (phase seeded by the full label)
  FlySenses phase;
  phase.configure(labels, false);
  const auto f_phase = run(phase, 20.0);
  double p_total = 0.0;
  for (const auto &f : f_phase)
    for (unsigned char b : f)
      p_total += b;
  check(std::fabs(p_total / n / 20.0 / r_spont - 1.0) < 0.05, "phase mode keeps the channel's rate");
}

}  // namespace

int main() {
  test_renewal_alone();
  test_population();
  std::printf("%s (%d failed)\n", failures ? "FAILED" : "all passed", failures);
  return failures ? 1 : 0;
}
