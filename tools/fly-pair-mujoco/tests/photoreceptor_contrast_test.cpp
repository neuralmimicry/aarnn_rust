// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Graded photoreceptors (vendor/se/fly_senses.hpp, LOCAL_CHANGES.md): checks of the model
// against the measurements it is built from, then a contrast-coding comparison of the two
// eye-to-brain encoders as the network receives them.
//
//   A. GradedPhotoreceptor alone (real fly time): impulse-response time to peak at the
//      dimmest and brightest backgrounds, light-adapted 3-dB cut-off, adapted plateau
//      depolarisation, for R1-6 and R7/R8. Checked against Juusola & Hardie 2001
//      (t_p 40 -> 20 ms, cut-off ~25 Hz, plateau 25-40 mV bright); exit 1 if outside.
//   B. FlySenses as fly_pair_world drives it (0.25 ms physics steps, an eye frame and a
//      take() every 2 ms of model time), 100 R1-6 channels under one stimulus, in both
//      modes. The drive each brain frame delivers per channel (spike-equivalent events, as
//      fly_pair_brains applies it):
//        spike   : the latched bit, plus the brains' 1 % random floor
//        graded  : level / 255 x 100 Hz real (35.4 Hz model) x 2 ms, photon shot noise on
//        graded0 : the same without photon noise (8-bit quantisation only)
//      and that drive through a 10 ms (model) first-order membrane, the LMC's graded tau.
//      Per stimulus: sinusoidal contrast c at f (real Hz) on a 0.3 background, and +-30 %
//      contrast steps. Reported: the contrast transfer (drive modulation / stimulus
//      contrast), the coding SNR (variance at f / the rest), per channel and summed over
//      the 100 channels, and the step latency.
//
// build (one line): g++ -O2 -std=c++17 -Wall -Wextra -I tools/fly-pair-mujoco/vendor/se
//   tools/fly-pair-mujoco/tests/photoreceptor_contrast_test.cpp -o photoreceptor_contrast_test
// run:   photoreceptor_contrast_test [--json OUT.json]

#include <chrono>
#include <cmath>
#include <complex>
#include <cstdio>
#include <fstream>
#include <random>
#include <string>
#include <vector>

#include "fly_senses.hpp"

using namespace nm_webots::fly;

namespace {

constexpr double kPi = 3.14159265358979323846;
constexpr double kPhysMs = 0.25;   // model ms per physics step (fly_pair_arena.xml)
constexpr int kStepsPerFrame = 8;  // 2 ms model frame
constexpr double kFrameMs = kPhysMs * kStepsPerFrame;
constexpr double kGradedHzModel = 100.0 / 2.8284271247461903;  // 100 Hz real
constexpr double kLmcTauMs = 10.0;                               // model ms

int failures = 0;
void check(bool ok, const std::string &what) {
  std::printf("  [%s] %s\n", ok ? "ok" : "FAIL", what.c_str());
  if (!ok)
    ++failures;
}

// ---- A. the model alone -------------------------------------------------------------
struct Impulse {
  double tp_ms, onset_ms, peak;
};
Impulse impulse(double i0, double slow) {
  GradedPhotoreceptor p;
  p.slow = slow;
  p.prime(i0);
  const double y0 = p.y;
  const int flash = static_cast<int>(std::lround(1e-3 / kPrStepS));  // 1 ms, +100 %
  const int n = static_cast<int>(std::lround(0.3 / kPrStepS));
  std::vector<double> r(static_cast<std::size_t>(n));
  for (int k = 0; k < n; ++k) {
    p.step(k < flash ? 2.0 * i0 : i0, nullptr);
    r[static_cast<std::size_t>(k)] = p.y - y0;
  }
  int kp = 0;
  for (int k = 0; k < n; ++k)
    if (r[static_cast<std::size_t>(k)] > r[static_cast<std::size_t>(kp)])
      kp = k;
  int ko = 0;
  while (ko < kp && r[static_cast<std::size_t>(ko)] < 0.01 * r[static_cast<std::size_t>(kp)])
    ++ko;
  return {(kp + 1) * kPrStepS * 1e3, ko * kPrStepS * 1e3, r[static_cast<std::size_t>(kp)]};
}

// Amplitude of y at f under contrast c (after 1 s settling, over whole cycles >= 1 s).
double sine_gain(double i0, double slow, double f, double c) {
  GradedPhotoreceptor p;
  p.slow = slow;
  p.prime(i0);
  const int settle = static_cast<int>(std::lround(1.0 / kPrStepS));
  const double cycles = std::max(4.0, std::ceil(f * 1.0));
  const int n = static_cast<int>(std::lround(cycles / f / kPrStepS));
  std::complex<double> acc = 0.0;
  for (int k = 0; k < settle + n; ++k) {
    const double t = k * kPrStepS;
    p.step(i0 * (1.0 + c * std::sin(2.0 * kPi * f * t)), nullptr);
    if (k >= settle)
      acc += p.y * std::exp(std::complex<double>(0.0, -2.0 * kPi * f * t));
  }
  return 2.0 * std::abs(acc) / n;
}

struct Band {
  double peak_hz, peak_gain, cutoff_hz;
};
Band band(double i0, double slow) {
  std::vector<double> fs;
  for (double f = 0.5; f <= 200.0; f *= 1.12)
    fs.push_back(f);
  std::vector<double> g;
  for (double f : fs)
    g.push_back(sine_gain(i0, slow, f, 0.05) / 0.05);
  std::size_t kp = 0;
  for (std::size_t k = 0; k < g.size(); ++k)
    if (g[k] > g[kp])
      kp = k;
  const double half = g[kp] / std::sqrt(2.0);
  double cut = fs.back();
  for (std::size_t k = kp; k + 1 < g.size(); ++k)
    if (g[k + 1] < half) {
      const double t = (g[k] - half) / (g[k] - g[k + 1]);
      cut = std::exp(std::log(fs[k]) + t * (std::log(fs[k + 1]) - std::log(fs[k])));
      break;
    }
  return {fs[kp], g[kp], cut};
}

// ---- B. the two encoders through FlySenses -------------------------------------------
struct Drive {
  // per channel, per frame: spike-equivalent events delivered by the brain
  std::vector<std::vector<double>> x;
  std::vector<double> t_real;  // frame start, real s
  double ms_per_frame = 0.0;   // FlySenses update + take cost
};

// Encoders compared: the spike encoder, graded with photon shot noise, graded noiseless.
enum class Mode { spike, graded, graded_noiseless };
const char *mode_name(Mode m) {
  return m == Mode::spike ? "spike" : m == Mode::graded ? "graded" : "graded0";
}

template <typename Stim>
Drive run(Mode mode, int channels, double seconds_real, Stim stim, std::uint64_t seed) {
  const PhotoreceptorIo io = mode == Mode::spike ? PhotoreceptorIo::spike : PhotoreceptorIo::graded;
  std::vector<std::string> labels;
  for (int i = 0; i < channels; ++i) {
    char b[48];
    std::snprintf(b, sizeof b, "dros_s_eye_l_%03d_r16", i);
    labels.emplace_back(b);
  }
  FlySenses s;
  s.set_photoreceptor_io(io, mode == Mode::graded, seed);
  s.configure(labels, false);
  if (s.mapped() != labels.size()) {
    std::printf("labels did not map (%zu of %zu)\n", s.mapped(), labels.size());
    std::exit(2);
  }
  std::vector<float> rgb(static_cast<std::size_t>(kOmmatidiumCount) * 3, 0.0f);
  FlySenseInput in;
  in.dt_model_ms = kPhysMs;
  in.eye_rgb = {rgb.data(), nullptr};
  const double model_per_real = time_stretch();
  const long frames = std::lround(seconds_real * model_per_real * 1e3 / kFrameMs);
  Drive d;
  d.x.assign(static_cast<std::size_t>(channels), std::vector<double>(static_cast<std::size_t>(frames)));
  d.t_real.resize(static_cast<std::size_t>(frames));
  std::mt19937_64 rng(seed);
  std::uniform_real_distribution<double> uni(0.0, 1.0);
  std::vector<unsigned char> frame;
  double cost_s = 0.0;
  for (long k = 0; k < frames; ++k) {
    const double t = k * kFrameMs * 1e-3 / model_per_real;
    d.t_real[static_cast<std::size_t>(k)] = t;
    const float v = static_cast<float>(stim(t));
    for (int i = 0; i < channels; ++i)
      for (int c = 0; c < 3; ++c)
        rgb[static_cast<std::size_t>(3 * i + c)] = v;
    const auto t0 = std::chrono::steady_clock::now();
    for (int st = 0; st < kStepsPerFrame; ++st) {
      in.eye_frame = st == 0;
      s.update(in);
    }
    s.take(frame);
    cost_s += std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count();
    for (int i = 0; i < channels; ++i) {
      const double b = frame[static_cast<std::size_t>(i)];
      double e;
      if (io == PhotoreceptorIo::graded)
        e = b / 255.0 * kGradedHzModel * kFrameMs * 1e-3;
      else
        e = (b != 0.0 || uni(rng) < 0.01) ? 1.0 : 0.0;
      d.x[static_cast<std::size_t>(i)][static_cast<std::size_t>(k)] = e;
    }
  }
  d.ms_per_frame = cost_s * 1e3 / static_cast<double>(frames);
  return d;
}

// FlySenses cost per 2 ms model frame for one fly's full eye (2 x 721 x R1-6, R7, R8).
double frame_cost_ms(Mode mode, int frames) {
  std::vector<std::string> labels;
  for (const char *side : {"l", "r"})
    for (int i = 0; i < kOmmatidiumCount; ++i)
      for (const char *r : {"r16", "r7", "r8"}) {
        char b[48];
        std::snprintf(b, sizeof b, "dros_s_eye_%s_%03d_%s", side, i, r);
        labels.emplace_back(b);
      }
  FlySenses s;
  s.set_photoreceptor_io(mode == Mode::spike ? PhotoreceptorIo::spike : PhotoreceptorIo::graded,
                         mode == Mode::graded, 3);
  s.configure(labels, false);
  std::vector<float> rgb[2];
  FlySenseInput in;
  in.dt_model_ms = kPhysMs;
  for (int e = 0; e < 2; ++e) {
    rgb[e].resize(static_cast<std::size_t>(kOmmatidiumCount) * 3);
    for (std::size_t k = 0; k < rgb[e].size(); ++k)
      rgb[e][k] = 0.05f + 0.5f * static_cast<float>((k * 2654435761u) % 1000u) / 1000.0f;
    in.eye_rgb[static_cast<std::size_t>(e)] = rgb[e].data();
  }
  std::vector<unsigned char> frame;
  const auto t0 = std::chrono::steady_clock::now();
  for (int k = 0; k < frames; ++k) {
    for (int st = 0; st < kStepsPerFrame; ++st) {
      in.eye_frame = st == 0;
      s.update(in);
    }
    s.take(frame);
  }
  return std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count() / frames;
}

std::vector<double> membrane(const std::vector<double> &x) {
  std::vector<double> y(x.size());
  const double k = 1.0 - std::exp(-kFrameMs / kLmcTauMs);
  double v = 0.0;
  for (std::size_t i = 0; i < x.size(); ++i) {
    v += k * (x[i] / (kFrameMs * 1e-3) - v);  // events/s (model)
    y[i] = v;
  }
  return y;
}

struct Coding {
  double mean, transfer, snr;
};
// Over frames [k0, end): modulation at f (real Hz) relative to the mean and the contrast,
// and the variance at f over the remaining variance.
Coding coding(const std::vector<double> &x, const std::vector<double> &t, std::size_t k0, double f,
              double c) {
  const std::size_t n = x.size() - k0;
  double mean = 0.0;
  for (std::size_t k = k0; k < x.size(); ++k)
    mean += x[k];
  mean /= static_cast<double>(n);
  std::complex<double> acc = 0.0;
  double var = 0.0;
  for (std::size_t k = k0; k < x.size(); ++k) {
    acc += (x[k] - mean) * std::exp(std::complex<double>(0.0, -2.0 * kPi * f * t[k]));
    var += (x[k] - mean) * (x[k] - mean);
  }
  var /= static_cast<double>(n);
  const double amp = 2.0 * std::abs(acc) / static_cast<double>(n);
  const double sig = 0.5 * amp * amp;
  return {mean, mean > 0.0 ? amp / mean / c : 0.0, sig / std::max(1e-30, var - sig)};
}

std::vector<double> population(const Drive &d) {
  std::vector<double> p(d.t_real.size(), 0.0);
  for (const auto &ch : d.x)
    for (std::size_t k = 0; k < p.size(); ++k)
      p[k] += ch[k];
  return p;
}

}  // namespace

int main(int argc, char **argv) {
  std::string json_out;
  for (int i = 1; i < argc; ++i)
    if (std::string(argv[i]) == "--json" && i + 1 < argc)
      json_out = argv[++i];
  std::ofstream js;
  if (!json_out.empty())
    js.open(json_out);
  if (js)
    js << "{\"schema\":\"photoreceptor-contrast-test-v1\",\"model\":{";

  std::printf("A. graded photoreceptor model (real fly time)\n");
  const double dim = 1e-4, bright = 1.0;
  for (int cls = 0; cls < 2; ++cls) {
    const double slow = cls == 0 ? 1.0 : kPrInnerSlow;
    const char *name = cls == 0 ? "R1-6" : "R7/R8";
    const Impulse id = impulse(dim, slow), ib = impulse(bright, slow);
    const Band bd = band(dim, slow), bb = band(bright, slow);
    std::printf(" %s: impulse t_p dim %.1f ms (onset %.1f), bright %.1f ms (onset %.1f)\n", name,
                id.tp_ms, id.onset_ms, ib.tp_ms, ib.onset_ms);
    std::printf(" %s: band-pass peak dim %.1f Hz, bright %.1f Hz; 3-dB cut-off dim %.1f Hz, bright %.1f Hz\n",
                name, bd.peak_hz, bb.peak_hz, bd.cutoff_hz, bb.cutoff_hz);
    if (cls == 0) {
      check(id.tp_ms > 36.0 && id.tp_ms < 44.0, "R1-6 dim t_p ~40 ms (Juusola & Hardie 2001)");
      check(ib.tp_ms > 17.0 && ib.tp_ms < 23.0, "R1-6 bright t_p ~20 ms (Juusola & Hardie 2001)");
      check(bb.cutoff_hz > 18.0 && bb.cutoff_hz < 32.0,
            "R1-6 bright-adapted 3-dB cut-off ~25 Hz (Juusola & Hardie 2001)");
      check(bd.cutoff_hz < bb.cutoff_hz, "R1-6 bandwidth rises with the background");
    } else {
      check(ib.tp_ms > 1.3 * 20.0, "R7/R8 slower than R1-6 (ASSUMED 1.5x)");
    }
    if (js)
      js << (cls ? "," : "") << "\"" << name << "\":{\"tp_dim_ms\":" << id.tp_ms
         << ",\"tp_bright_ms\":" << ib.tp_ms << ",\"onset_dim_ms\":" << id.onset_ms
         << ",\"onset_bright_ms\":" << ib.onset_ms << ",\"cutoff_dim_hz\":" << bd.cutoff_hz
         << ",\"cutoff_bright_hz\":" << bb.cutoff_hz << ",\"peak_dim_hz\":" << bd.peak_hz
         << ",\"peak_bright_hz\":" << bb.peak_hz << "}";
  }
  std::printf(" adapted plateau (V - dark rest):");
  if (js)
    js << ",\"plateau_mv\":{";
  bool first = true;
  for (double l = -4.0; l <= 0.01; l += 1.0) {
    GradedPhotoreceptor p;
    p.prime(std::pow(10.0, l));
    std::printf(" BG%+.0f %.1f mV", l, p.membrane_mv() - kPrVDarkMv);
    if (js)
      js << (first ? "" : ",") << "\"" << l << "\":" << p.membrane_mv() - kPrVDarkMv;
    first = false;
    if (l > -1.5)
      check(p.membrane_mv() - kPrVDarkMv > 20.0 && p.membrane_mv() - kPrVDarkMv < 40.0,
            "bright plateau 20-40 mV above rest (Juusola & Hardie 2001: 25-40)");
  }
  std::printf("\n");
  if (js)
    js << "}},\"coding\":[";

  std::printf("\nB. contrast coding, 100 R1-6 channels, background 0.3, per brain frame (2 ms model)\n");
  std::printf(" %-7s %6s %5s | %9s %9s %9s | %9s %9s | %9s %9s\n", "mode", "f_Hz", "c", "mean_ev",
              "transfer", "snr_ch", "snr_ch_m", "snr_pop", "snr_pop_m", "ms/frame");
  const int channels = 100;
  const double i0 = 0.3, seconds = 5.0;
  bool firstrow = true;
  for (double f : {1.0, 4.0, 10.0, 20.0, 40.0})
    for (double c : {0.05, 0.1, 0.3})
      for (Mode io : {Mode::spike, Mode::graded, Mode::graded_noiseless}) {
        auto stim = [&](double t) { return i0 * (1.0 + c * std::sin(2.0 * kPi * f * t)); };
        const Drive d = run(io, channels, seconds, stim, 7);
        std::size_t k0 = 0;
        while (k0 < d.t_real.size() && d.t_real[k0] < 1.0)
          ++k0;
        // whole cycles from k0
        const double span = d.t_real.back() - d.t_real[k0];
        const double whole = std::floor(span * f) / f;
        std::size_t k1 = k0;
        while (k1 < d.t_real.size() && d.t_real[k1] < d.t_real[k0] + whole)
          ++k1;
        auto cut = [&](const std::vector<double> &v) {
          return std::vector<double>(v.begin(), v.begin() + static_cast<long>(k1));
        };
        const std::vector<double> tt = cut(d.t_real);
        double mean = 0.0, transfer = 0.0, snr = 0.0, snr_m = 0.0;
        for (const auto &ch : d.x) {
          const Coding a = coding(cut(ch), tt, k0, f, c);
          const Coding b = coding(cut(membrane(ch)), tt, k0, f, c);
          mean += a.mean;
          transfer += b.transfer;
          snr += a.snr;
          snr_m += b.snr;
        }
        mean /= channels;
        transfer /= channels;
        snr /= channels;
        snr_m /= channels;
        const std::vector<double> pop = population(d);
        const Coding p = coding(cut(pop), tt, k0, f, c);
        const Coding pm = coding(cut(membrane(pop)), tt, k0, f, c);
        const char *mode = mode_name(io);
        std::printf(" %-7s %6.1f %5.2f | %9.4f %9.3f %9.4f | %9.4f %9.3f | %9.3f %9.4f\n", mode, f, c,
                    mean, transfer, snr, snr_m, p.snr, pm.snr, d.ms_per_frame);
        if (js)
          js << (firstrow ? "" : ",") << "{\"mode\":\"" << mode << "\",\"f_hz\":" << f << ",\"c\":" << c
             << ",\"mean_events_per_frame\":" << mean << ",\"transfer_membrane\":" << transfer
             << ",\"snr_channel\":" << snr << ",\"snr_channel_membrane\":" << snr_m
             << ",\"snr_population\":" << p.snr << ",\"snr_population_membrane\":" << pm.snr
             << ",\"ms_per_frame\":" << d.ms_per_frame << "}";
        firstrow = false;
      }
  if (js)
    js << "],\"steps\":[";

  std::printf("\nC. +-30 %% contrast steps at 1 s (real), membrane-filtered drive, one channel and 100\n");
  bool firststep = true;
  for (double c : {0.3, -0.3})
    for (Mode io : {Mode::spike, Mode::graded, Mode::graded_noiseless}) {
      auto stim = [&](double t) { return t < 1.0 ? i0 : i0 * (1.0 + c); };
      const Drive d = run(io, channels, 1.5, stim, 11);
      const std::vector<double> pop = membrane(population(d));
      const std::vector<double> one = membrane(d.x[0]);
      auto stats = [&](const std::vector<double> &v, double a, double b, double &m, double &sd) {
        double s1 = 0.0, s2 = 0.0;
        int n = 0;
        for (std::size_t k = 0; k < v.size(); ++k)
          if (d.t_real[k] >= a && d.t_real[k] < b) {
            s1 += v[k];
            s2 += v[k] * v[k];
            ++n;
          }
        m = s1 / std::max(1, n);
        sd = std::sqrt(std::max(0.0, s2 / std::max(1, n) - m * m));
      };
      double m0, sd0, m1, sd1, o0, osd0, o1, osd1;
      stats(pop, 0.5, 1.0, m0, sd0);
      stats(pop, 1.03, 1.08, m1, sd1);
      stats(one, 0.5, 1.0, o0, osd0);
      stats(one, 1.03, 1.08, o1, osd1);
      // latency: first frame after the step where the population drive passes half the
      // 30-80 ms change
      const double half = m0 + 0.5 * (m1 - m0);
      double lat = -1.0;
      for (std::size_t k = 0; k < pop.size(); ++k)
        if (d.t_real[k] >= 1.0 && ((m1 > m0 && pop[k] >= half) || (m1 < m0 && pop[k] <= half))) {
          lat = (d.t_real[k] - 1.0) * 1e3;
          break;
        }
      const char *mode = mode_name(io);
      std::printf(" %-7s step %+4.0f %%: population change %+.1f%% (%.1f sd of baseline), one channel %.1f sd, "
                  "half-change latency %.1f ms real\n",
                  mode, c * 100.0, m0 > 0 ? 100.0 * (m1 - m0) / m0 : 0.0, std::abs(m1 - m0) / std::max(1e-12, sd0),
                  std::abs(o1 - o0) / std::max(1e-12, osd0), lat);
      if (js)
        js << (firststep ? "" : ",") << "{\"mode\":\"" << mode << "\",\"step\":" << c
           << ",\"pop_change_frac\":" << (m0 > 0 ? (m1 - m0) / m0 : 0.0)
           << ",\"pop_change_sd\":" << std::abs(m1 - m0) / std::max(1e-12, sd0)
           << ",\"one_change_sd\":" << std::abs(o1 - o0) / std::max(1e-12, osd0)
           << ",\"latency_ms_real\":" << lat << "}";
      firststep = false;
    }
  std::printf("\nD. FlySenses cost per 2 ms model frame, one fly's full eye (4326 channels)\n");
  if (js)
    js << "],\"cost_ms_per_frame\":{";
  bool firstcost = true;
  for (Mode io : {Mode::spike, Mode::graded, Mode::graded_noiseless}) {
    const double ms = frame_cost_ms(io, 400);
    std::printf(" %-7s %.3f ms\n", mode_name(io), ms);
    if (js)
      js << (firstcost ? "" : ",") << "\"" << mode_name(io) << "\":" << ms;
    firstcost = false;
  }
  if (js)
    js << "},\"failures\":" << failures << "}\n";
  std::printf("\n%s (%d failed)\n", failures ? "FAILED" : "all model checks passed", failures);
  return failures ? 1 : 0;
}
