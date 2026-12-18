// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Open-loop tests of the song mechanics of the wing motor (fly_wings.hpp set_song) and the
// sound of a song wing (fly_song_field.hpp). The MN spike trains here are synthetic test
// stimuli: in the world nothing scripts them, the networks' MNs drive the wings. They run
// on the real wing MN labels of the two networks (the vendored kMnOutputs rows: maleCNS
// for the male, BANC for the female) through the world's 2 ms spike drive (MnRateDrive).
// Brain time is model time (2 ms frames); the body's physics runs in real time, model time
// over sqrt(8), so the tables give both.
//   g++ -std=c++20 -O2 -I.. -I../vendor/se wing_song_tests.cpp -o wing_song_tests
//   ./wing_song_tests [--table]   (--table also prints the MN -> muscle -> wing DOF table)
// Prints the stimulus-response tables; exits non-zero on a failed check.

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <map>
#include <set>
#include <string>
#include <vector>

#include "fly_mn_rate_drive.hpp"
#include "song_test_support.hpp"

using namespace nm_webots::fly;
using namespace song_test;

namespace {

double real_ms(double model_ms) { return model_ms / time_stretch(); }
double degrees(double rad) { return rad * 180.0 / kPi; }

// The wing MN labels of one network, from the vendored output table.
std::vector<std::string> wing_labels(bool male) {
  std::vector<std::string> out;
  const char *dataset = male ? "malecns" : "banc";
  for (int i = 0; i < kMnOutputRows; ++i)
    if (std::strcmp(kMnOutputs[i].dataset, dataset) == 0 &&
        std::strcmp(kMnOutputs[i].effector, "wing") == 0)
      out.push_back(kMnOutputs[i].label);
  return out;
}

// A synthetic spike train (test stimulus): regular at rate_hz (brain Hz, at most one spike
// per frame) from start_ms to stop_ms (brain ms), optionally only in bursts of burst_ms
// every burst_period_ms; the outputs are desynchronised by golden-ratio phases.
struct Train {
  std::vector<std::size_t> outputs;
  double rate_hz = 0.0;
  double start_ms = 0.0, stop_ms = 1e12;
  double burst_period_ms = 0.0, burst_ms = 0.0;
};

// One network's wing MNs, the world's spike drive and the wing motor.
class Rig {
 public:
  explicit Rig(bool male, bool song = true) : male_(male) {
    labels_ = wing_labels(male);
    map_ = FlyMotorMap::from_labels(labels_);
    wings.set_sex(male);
    wings.configure(map_);
    wings.set_song(song);
    drive_.configure(map_, male);
  }
  bool male() const { return male_; }
  const FlyMotorMap &map() const { return map_; }
  // The resolved outputs of a flight class on a side (0 left, 1 right, -1 both).
  std::vector<std::size_t> outputs(const char *cls, int side) const {
    std::vector<std::size_t> out;
    const int c = flight_class_index(cls);
    for (std::size_t o = 0; o < map_.outputs.size(); ++o) {
      const auto &spec = map_.outputs[o];
      if (spec.effector != Effector::wing || spec.flight_class != c || !spec.inert.empty())
        continue;
      if (side >= 0 && (spec.side == "right") != (side == 1))
        continue;
      out.push_back(o);
    }
    return out;
  }
  // A class on a side firing at `fraction` of its full rate (MnRateDrive).
  Train tonic(const char *cls, int side, double fraction, double start_ms = 0.0,
              double stop_ms = 1e12) const {
    Train t;
    t.outputs = outputs(cls, side);
    t.rate_hz = t.outputs.empty() ? 0.0 : fraction * drive_.full_rate_hz(t.outputs[0]);
    t.start_ms = start_ms;
    t.stop_ms = stop_ms;
    return t;
  }
  // All the power MNs (DLM, DVM, both sides) at rate_hz.
  Train power(double rate_hz, double start_ms = 0.0, double stop_ms = 1e12) const {
    Train t;
    t.outputs = outputs("DLM", -1);
    const auto dvm = outputs("DVM", -1);
    t.outputs.insert(t.outputs.end(), dvm.begin(), dvm.end());
    t.rate_hz = rate_hz;
    t.start_ms = start_ms;
    t.stop_ms = stop_ms;
    return t;
  }
  void step(const std::vector<Train> &trains) {
    for (const auto &t : trains)
      fire(t);
    drive_.excitation(now_ms, exc_);
    wings.step(exc_, kDtModelMs);
    now_ms += kDtModelMs;
  }

  FlyWingMuscles wings;
  double now_ms = 0.0;  // brain (model) time

 private:
  void fire(const Train &t) {
    if (now_ms < t.start_ms || now_ms >= t.stop_ms || !(t.rate_hz > 0.0))
      return;
    if (t.burst_period_ms > 0.0 && std::fmod(now_ms - t.start_ms, t.burst_period_ms) >= t.burst_ms)
      return;
    for (std::size_t i = 0; i < t.outputs.size(); ++i) {
      const double phase = std::fmod(0.6180339887 * static_cast<double>(i), 1.0);
      const double a = (now_ms - t.start_ms) * 1e-3 * t.rate_hz + phase;
      if (std::floor(a + kDtModelMs * 1e-3 * t.rate_hz) > std::floor(a))
        drive_.spike(t.outputs[i], now_ms);
    }
  }
  bool male_;
  std::vector<std::string> labels_;
  FlyMotorMap map_;
  MnRateDrive drive_;
  std::vector<double> exc_;
};

// One frame of a wing's state.
struct WingFrame {
  double extension = 0.0, sine = 0.0, ring = 0.0, ring_y = 0.0, f0 = 0.0, ring_hz = 0.0;
  bool vibration = false, powered = false;
  WingPose pose{};
  WingSound sound;
};
struct Frame {
  double brain_ms = 0.0;
  bool flying = false;
  std::array<WingFrame, 2> wing{};
};
Frame record(const Rig &rig) {
  Frame f;
  f.brain_ms = rig.now_ms;
  f.flying = rig.wings.flying();
  for (bool right : {false, true}) {
    WingFrame &w = f.wing[right ? 1 : 0];
    const WingEnvelope env = rig.wings.envelope(right);
    w.extension = rig.wings.extension(right);
    w.sine = rig.wings.sine(right);
    w.ring = rig.wings.ring(right);
    w.ring_y = rig.wings.ring_displacement(right);
    w.f0 = env.frequency_hz;
    w.ring_hz = env.ring_hz;
    w.vibration = env.vibration;
    w.powered = env.powered;
    w.pose = env.vibration || !env.powered
                 ? rest_pose(env, folded_wing_pose(right), rig.wings.song_phase(right))
                 : wing_pose(env, right, rig.wings.hover(), rig.wings.phase());
    w.sound = wing_sound(env, right, rig.wings.hover(), motor_body(rig.male()));
  }
  return f;
}
std::vector<Frame> run(Rig &rig, const std::vector<Train> &trains, double brain_ms) {
  std::vector<Frame> out;
  const long n = std::lround(brain_ms / kDtModelMs);
  for (long k = 0; k < n; ++k) {
    rig.step(trains);
    out.push_back(record(rig));
  }
  return out;
}

bool folded_exactly(const WingFrame &w, bool right) {
  const WingPose f = folded_wing_pose(right);
  return w.pose.stroke == f.stroke && w.pose.deviation == f.deviation &&
         w.pose.pitch_offset == f.pitch_offset && !w.sound.any();
}

// ---------------------------------------------------------------------------------------
void test_labels() {
  for (bool male : {true, false}) {
    const Rig rig(male);
    std::size_t wing = 0;
    for (const auto &spec : rig.map().outputs)
      wing += spec.effector == Effector::wing && spec.inert.empty();
    check(rig.wings.channels() == wing, "every resolved wing MN is a wing channel");
    for (const char *cls : {"b1", "b2", "i1", "iii1", "iii3", "hg1", "ps1"})
      for (int side : {0, 1})
        check(!rig.outputs(cls, side).empty(), "song classes on both sides of both networks");
    check(rig.outputs("iii4", 0).size() == 1 && rig.outputs("iii4", 1).size() == 1,
          "iii4 on both sides");
  }
}

// Silence: folded, still and silent, exactly the folded rest pose.
void test_silence() {
  Rig rig(true);
  const auto frames = run(rig, {}, 1000.0);
  bool ok = true;
  for (const auto &f : frames)
    for (bool right : {false, true})
      ok = ok && folded_exactly(f.wing[right ? 1 : 0], right) && !f.flying;
  check(ok, "silence: both wings folded, still and silent");
  check(!rig.wings.vibrating(), "silence: not vibrating");
}

struct Summary {
  double extension[2] = {0, 0}, sine[2] = {0, 0}, ring_max[2] = {0, 0}, stroke[2] = {0, 0};
  double f0 = 0.0;
  bool left_folded = true, any_flying = false;
};
Summary summarise(const std::vector<Frame> &frames, double from_brain_ms) {
  Summary s;
  int n = 0;
  for (const auto &f : frames) {
    s.left_folded = s.left_folded && folded_exactly(f.wing[0], false);
    s.any_flying = s.any_flying || f.flying;
    if (f.brain_ms < from_brain_ms)
      continue;
    ++n;
    for (int side = 0; side < 2; ++side) {
      s.extension[side] += f.wing[static_cast<std::size_t>(side)].extension;
      s.sine[side] += f.wing[static_cast<std::size_t>(side)].sine;
      s.stroke[side] += f.wing[static_cast<std::size_t>(side)].pose.stroke;
      s.ring_max[side] = std::max(s.ring_max[side], f.wing[static_cast<std::size_t>(side)].ring);
    }
    s.f0 += f.wing[1].f0;
  }
  for (int side = 0; side < 2; ++side) {
    s.extension[side] /= std::max(1, n);
    s.sine[side] /= std::max(1, n);
    s.stroke[side] /= std::max(1, n);
  }
  s.f0 /= std::max(1, n);
  return s;
}

// The pulses of a wing's ring: runs above 20 % of the peak ring amplitude and above twice
// the ring before from_brain_ms (the floor: the buzz of the extension's own tonic drive),
// runs closer than one ring period merged. Cycles: zero crossings of the ring / 2 within a
// pulse; the waveform's carrier from the mean half period between them.
struct Pulses {
  int count = 0;
  double duration_ms = 0.0, cycles = 0.0, carrier_hz = 0.0, zero_cross_hz = 0.0, ipi_ms = 0.0,
         peak_deg = 0.0, floor_deg = 0.0;
};
Pulses pulses(const std::vector<Frame> &frames, int side, double from_brain_ms,
              double floor_from_brain_ms) {
  Pulses p;
  const auto s = static_cast<std::size_t>(side);
  double peak = 0.0, floor = 0.0;
  for (const auto &f : frames) {
    if (f.brain_ms >= from_brain_ms)
      peak = std::max(peak, f.wing[s].ring);
    else if (f.brain_ms >= floor_from_brain_ms)
      floor = std::max(floor, f.wing[s].ring);
  }
  p.floor_deg = degrees(floor);
  if (!(peak > 0.0))
    return p;
  const double thr = std::max(0.2 * peak, 2.0 * floor);
  struct Run {
    double start, end;
  };
  std::vector<Run> runs;
  double carrier = 0.0;
  int carrier_n = 0;
  for (const auto &f : frames) {
    if (f.brain_ms < from_brain_ms || !(f.wing[s].ring > thr))
      continue;
    const double t = real_ms(f.brain_ms);
    const double period_ms = 1e3 / std::max(1.0, f.wing[s].ring_hz);
    if (!runs.empty() && t - runs.back().end <= period_ms)
      runs.back().end = t;
    else
      runs.push_back({t, t});
    carrier += f.wing[s].ring_hz;
    ++carrier_n;
  }
  double half_sum = 0.0, half_n = 0.0;
  for (const Run &r : runs) {
    int crossings = 0;
    double last = -1.0;
    for (std::size_t k = 1; k < frames.size(); ++k) {
      const double t = real_ms(frames[k].brain_ms);
      if (t < r.start || t > r.end + real_ms(kDtModelMs))
        continue;
      const double y0 = frames[k - 1].wing[s].ring_y, y1 = frames[k].wing[s].ring_y;
      if ((y0 < 0.0) == (y1 < 0.0))
        continue;
      const double tc = t - real_ms(kDtModelMs) * y1 / (y1 - y0);
      if (last >= 0.0) {
        half_sum += tc - last;
        half_n += 1.0;
      }
      last = tc;
      ++crossings;
    }
    p.duration_ms += r.end - r.start + real_ms(kDtModelMs);
    p.cycles += 0.5 * crossings;
  }
  p.count = static_cast<int>(runs.size());
  if (p.count > 0) {
    p.duration_ms /= p.count;
    p.cycles /= p.count;
  }
  if (runs.size() > 1)
    p.ipi_ms = (runs.back().start - runs.front().start) / static_cast<double>(runs.size() - 1);
  p.carrier_hz = carrier_n ? carrier / carrier_n : 0.0;
  p.zero_cross_hz = half_n > 0.0 ? 0.5e3 / (half_sum / half_n) : 0.0;
  p.peak_deg = degrees(peak);
  return p;
}

// JO rates of a receiver listening to a recorded emitter (frames from_brain_ms on) at
// `head` (real mm), against the same span of silence. Returns {A0 song, A0 silence, B0
// song, B0 silence} of the nearer antenna, Hz.
std::array<double, 4> jo_response(const std::vector<Frame> &frames, double from_brain_ms,
                                  const Vec3 &head, bool receiver_male, double *heard_mm_s) {
  FlySenses s;
  const auto labels = jo_labels();
  std::array<double, 4> out{};
  for (int pass = 0; pass < 2; ++pass) {
    s.configure(labels, receiver_male);
    FlySenseInput quiet;
    quiet.dt_model_ms = kDtModelMs;
    s.update(quiet);
    const auto c0 = s.counts();
    long n = 0;
    double loudest = 0.0;
    for (const auto &f : frames) {
      if (f.brain_ms < from_brain_ms)
        continue;
      FlySenseInput in = quiet;
      if (pass == 0) {
        const std::array<WingSound, 2> src{f.wing[0].sound, f.wing[1].sound};
        const Heard h = listen(src, head, receiver_male);
        in.sound_mm_s = h.mm_s;
        in.sound_hz = h.hz;
        for (const auto &side : h.mm_s)
          for (double u : side)
            loudest = std::max(loudest, u);
      }
      s.update(in);
      ++n;
    }
    const auto c1 = s.counts();
    const double secs = n * real_seconds(kDtModelMs);
    // label order per antenna: a0 a1 b0 b1 c0 c1 e0 e1 d f; the nearer antenna (larger A)
    const double la = (c1[0] - c0[0]) / secs, ra = (c1[10] - c0[10]) / secs;
    const std::size_t base = la >= ra ? 0 : 10;
    out[static_cast<std::size_t>(pass == 0 ? 0 : 1)] = (c1[base] - c0[base]) / secs;
    out[static_cast<std::size_t>(pass == 0 ? 2 : 3)] = (c1[base + 2] - c0[base + 2]) / secs;
    if (pass == 0 && heard_mm_s)
      *heard_mm_s = loudest;
  }
  return out;
}

// A receiver's head at `bl` female body lengths from the emitter's root, at `bearing_deg`
// (0 ahead, -90 to the emitter's right).
Vec3 head_at(double bl, double bearing_deg) {
  const double d = bl * kFemaleLengthMm, a = bearing_deg * kPi / 180.0;
  return Vec3{d * std::cos(a), d * std::sin(a), 0.0};
}

void print_jo(const char *what, const std::vector<Frame> &frames, double from_brain_ms,
              bool receiver_male, bool expect) {
  std::printf("  %s: partner %s JO (nearer antenna, Hz; mean over the song)\n", what,
              receiver_male ? "male" : "female");
  std::printf("    %-22s %10s | %-16s | %-16s\n", "receiver", "u mm/s", "A0 song/silence",
              "B0 song/silence");
  struct Where {
    const char *name;
    double bl, bearing;
  };
  for (const Where w :
       {Where{"1 BL, singer's right", 1.0, -90.0}, Where{"2 BL, singer's right", 2.0, -90.0},
        Where{"5 BL, singer's right", 5.0, -90.0}, Where{"2 BL, singer's left", 2.0, 90.0},
        Where{"2 BL, behind", 2.0, 180.0}}) {
    double u = 0.0;
    const auto r = jo_response(frames, from_brain_ms, head_at(w.bl, w.bearing), receiver_male, &u);
    std::printf("    %-22s %10.3f | %6.0f / %-7.0f | %6.0f / %-7.0f\n", w.name, u, r[0], r[1], r[2],
                r[3]);
    if (expect && w.bl == 1.0)
      check(r[0] + r[2] > r[1] + r[3] + 20.0, "the partner's JO responds to the song at 1 BL");
  }
}

// ---------------------------------------------------------------------------------------
// Unilateral extension: b1 of one side (the tonic basalar), tonic; nothing else.
void test_extension(bool male) {
  std::printf("\n%s: right b1 tonic at its full rate (no power, no hg1)\n",
              male ? "MALE" : "FEMALE");
  Rig rig(male);
  const auto frames = run(rig, {rig.tonic("b1", 1, 1.0)}, 2000.0);
  const Summary s = summarise(frames, 1000.0);
  std::printf(
      "  extension L %.3f R %.3f; stroke DOF L %.3f (folded %.3f) R %.3f rad; ring max L %.3f R "
      "%.3f deg; sine R %.3f deg\n",
      s.extension[0], s.extension[1], s.stroke[0], folded_wing_pose(false).stroke, s.stroke[1],
      degrees(s.ring_max[0]), degrees(s.ring_max[1]), degrees(s.sine[1]));
  check(s.extension[1] > 0.9 && s.extension[0] == 0.0, "only the right wing extends");
  check(s.left_folded, "the left wing stays exactly folded and silent");
  check(degrees(s.ring_max[1]) < 1.0, "a tonic drive above the resonance stays quiet");
  check(!s.any_flying, "no flight");
  // and it folds back when the drive stops
  const auto after = run(rig, {}, 3000.0);
  check(after.back().wing[1].extension < 0.01 && folded_exactly(after.back().wing[0], false),
        "the wing folds back when b1 stops");
}

// Sine: extension + hg1 tonic + the power MNs at a sub-flight rate.
std::vector<Frame> sine_song(Rig &rig, double power_hz, double ms) {
  return run(rig, {rig.tonic("b1", 1, 1.0), rig.tonic("hg1", 1, 0.9), rig.power(power_hz)}, ms);
}

void test_sine(bool male) {
  std::printf("\n%s: right b1 tonic 1.0, hg1 tonic 0.9, power MNs %.1f Hz (sub-flight)\n",
              male ? "MALE" : "FEMALE", 0.6);
  Rig rig(male);
  const auto frames = sine_song(rig, 0.6, 6000.0);
  const Summary s = summarise(frames, 3000.0);
  std::printf(
      "  extension L %.3f R %.3f; sine L %.2f R %.2f deg at %.1f Hz; ring max R %.2f deg; "
      "flying %d\n",
      s.extension[0], s.extension[1], degrees(s.sine[0]), degrees(s.sine[1]), s.f0,
      degrees(s.ring_max[1]), s.any_flying);
  check(!s.any_flying, "sub-flight power: no flight");
  check(degrees(s.sine[1]) > 3.0 && s.sine[0] == 0.0, "the right wing alone vibrates (sine)");
  check(s.left_folded, "sine: the left wing stays folded and silent");
  const double expect_f0 =
      male ? 150.0 : 150.0 * std::sqrt(kMotorBodies[1].length_ratio / kMotorBodies[0].length_ratio);
  check(near(s.f0, expect_f0, 0.05), "sine carrier: the sine frequency (tension MNs silent)");
  const WingSound &snd = frames.back().wing[1].sound;
  std::printf(
      "  right-wing source: sine %.1f Hz D = %.0f mm^4/s, ring %.1f Hz D = %.0f, axis "
      "(%.2f, %.2f, %.2f)\n",
      snd.hz[0], snd.moment_mm4_s[0], snd.hz[1], snd.moment_mm4_s[1], snd.axis[0][0],
      snd.axis[0][1], snd.axis[0][2]);
  print_jo("sine", frames, 3000.0, !male, true);
  // flight overrides song: raise the power MNs to a flight rate
  std::printf("  then the power MNs at 5 Hz (flight):\n");
  const auto flight = run(
      rig, {rig.tonic("b1", 1, 1.0), rig.tonic("hg1", 1, 0.9), rig.power(5.0, rig.now_ms)}, 4000.0);
  bool override_ok = true, flew = false;
  for (const auto &f : flight)
    if (f.flying) {
      flew = true;
      for (const auto &w : f.wing)
        override_ok = override_ok && !w.vibration && w.sine == 0.0 && w.ring == 0.0 && w.powered;
    }
  const Frame &last = flight.back();
  std::printf("    flying %d; both wings beat at %.0f Hz, sine %.2f / %.2f deg, ring %.2f / %.2f\n",
              last.flying, last.wing[1].f0, degrees(last.wing[0].sine), degrees(last.wing[1].sine),
              degrees(last.wing[0].ring), degrees(last.wing[1].ring));
  check(flew && override_ok, "flight overrides song: both wings take the flight envelope");
}

// Pulses: extension + bursts of i1 (test stimulus) every burst_period_ms, each about half
// a ring period long (6 brain ms = 2.1 ms real).
void test_pulse(bool male, bool with_ps1) {
  const double period = 100.0, burst = 6.0;  // brain ms
  std::printf(
      "\n%s: right b1 tonic 1.0; i1%s bursts of %.0f ms every %.0f ms (brain; %.1f / "
      "%.1f ms real)\n",
      male ? "MALE" : "FEMALE", with_ps1 ? " + ps1" : "", burst, period, real_ms(burst),
      real_ms(period));
  Rig rig(male);
  std::vector<Train> trains{rig.tonic("b1", 1, 1.0)};
  for (const char *cls : {"i1", "ps1"}) {
    if (std::strcmp(cls, "ps1") == 0 && !with_ps1)
      continue;
    Train t = rig.tonic(cls, 1, 1.0, 1000.0);
    t.rate_hz = 1000.0 / kDtModelMs;  // a spike every frame within the burst
    t.burst_period_ms = period;
    t.burst_ms = burst;
    trains.push_back(t);
  }
  const auto frames = run(rig, trains, 3000.0);
  const Pulses p = pulses(frames, 1, 1000.0, 500.0);
  const Pulses q = pulses(frames, 0, 1000.0, 500.0);
  const Summary s = summarise(frames, 1500.0);
  std::printf(
      "  right: %d pulses, peak ring %.2f deg (tonic floor %.2f), duration %.2f ms, %.2f "
      "cycles/pulse, carrier %.1f "
      "Hz (zero crossings %.1f Hz), IPI %.2f ms real (%.1f brain); left: %d pulses, folded %d\n",
      p.count, p.peak_deg, p.floor_deg, p.duration_ms, p.cycles, p.carrier_hz, p.zero_cross_hz,
      p.ipi_ms, p.ipi_ms * time_stretch(), q.count, s.left_folded);
  check(p.count >= 19, "a pulse per burst on the right wing");
  check(near(p.ipi_ms, real_ms(period), 0.02), "IPI = the MN burst interval");
  check(p.cycles >= 0.5 && p.cycles <= 3.0, "pulses of one to a few cycles");
  check(near(p.zero_cross_hz, p.carrier_hz, 0.1), "the waveform's carrier is the ring frequency");
  const double sine_hz = FlyWingMuscles::kSongResonanceHz * p.carrier_hz /
                         (FlyWingMuscles::kPulseResonanceHz *
                          std::sqrt(1.0 - FlyWingMuscles::zeta() * FlyWingMuscles::zeta()));
  check(p.carrier_hz > 1.4 * sine_hz, "the pulse carrier is well above the sine's");
  check(q.count == 0 && s.left_folded, "pulse: the left wing stays folded and silent");
  check(!s.any_flying, "pulse: no flight");
  print_jo(with_ps1 ? "pulse + ps1" : "pulse", frames, 1500.0, !male, true);
}

// Bilateral flight with the song mechanics on and off: bit-identical flight.
void test_flight_unchanged(bool male) {
  Rig on(male, true), off(male, false);
  // take-off at 5 Hz power with tonic steering, a turn (b2 left, i1 right), 9 Hz, landing
  std::vector<Train> trains{on.power(5.0, 0.0, 3000.0), on.power(9.0, 3000.0, 5000.0)};
  for (const char *cls : {"b1", "b3", "i2", "iii3", "hg4"})
    trains.push_back(on.tonic(cls, -1, 0.5));
  trains.push_back(on.tonic("b2", 0, 0.6, 2000.0, 2600.0));
  trains.push_back(on.tonic("i1", 1, 0.6, 2000.0, 2600.0));
  trains.push_back(on.tonic("ps1", -1, 0.3, 3500.0, 4500.0));
  long flying = 0, mismatches = 0, frames = 0, grounded_song = 0;
  for (long k = 0; k < 6000; ++k) {
    on.step(trains);
    off.step(trains);
    ++frames;
    if (on.wings.phase() != off.wings.phase() || on.wings.flying() != off.wings.flying())
      ++mismatches;
    for (bool right : {false, true}) {
      const WingEnvelope a = on.wings.envelope(right), b = off.wings.envelope(right);
      if (on.wings.flying()) {
        const bool same =
            a.powered == b.powered && a.frequency_hz == b.frequency_hz &&
            a.ventral_rad == b.ventral_rad && a.dorsal_rad == b.dorsal_rad &&
            a.dev_ventral_rad == b.dev_ventral_rad && a.dev_dorsal_rad == b.dev_dorsal_rad &&
            a.aoa_down_rad == b.aoa_down_rad && a.aoa_up_rad == b.aoa_up_rad &&
            a.rotation_cycles == b.rotation_cycles && a.mean_stroke_rad == b.mean_stroke_rad &&
            a.downstroke_fraction == b.downstroke_fraction &&
            a.rotation_sharpness == b.rotation_sharpness && !a.vibration && !b.vibration;
        mismatches += !same;
        const WingForce fa = wing_force(a, right, on.wings.hover()),
                        fb = wing_force(b, right, off.wings.hover());
        for (int i = 0; i < 3; ++i)
          mismatches +=
              fa.force[static_cast<std::size_t>(i)] != fb.force[static_cast<std::size_t>(i)] ||
              fa.moment[static_cast<std::size_t>(i)] != fb.moment[static_cast<std::size_t>(i)];
      } else {
        grounded_song += on.wings.vibrating();
      }
    }
    flying += on.wings.flying();
  }
  std::printf(
      "\n%s flight, song mechanics on vs off: %ld frames, %ld flying, %ld mismatches, %ld "
      "grounded frames vibrating\n",
      male ? "MALE" : "FEMALE", frames, flying, mismatches, grounded_song);
  check(flying > 1000 && mismatches == 0, "bilateral flight is unchanged by the song mechanics");
}

// hear(): one frequency adds in phase, different frequencies in power.
void test_hear_mixing() {
  WingSound a, b;
  a.centre_real_mm = b.centre_real_mm = Vec3{0, 0, 0};
  a.axis[0] = b.axis[0] = Vec3{1, 0, 0};
  a.moment_mm4_s[0] = b.moment_mm4_s[0] = 1000.0;
  a.hz[0] = b.hz[0] = 150.0;
  const Vec3 at{3, 0, 0}, push{1, 0, 0};
  std::array<double, kSoundCarriers> one{}, one_hz{}, two{}, two_hz{};
  hear(std::array<WingSound, 1>{a}, at, push, one, one_hz);
  hear(std::array<WingSound, 2>{a, b}, at, push, two, two_hz);
  check(near(two[0], 2.0 * one[0], 1e-12) && two_hz[0] == 150.0, "one frequency: in phase");
  b.hz[0] = 218.0;
  hear(std::array<WingSound, 2>{a, b}, at, push, two, two_hz);
  check(near(two[0], std::sqrt(2.0) * one[0], 1e-12) && near(two_hz[0], 184.0, 1e-12),
        "two frequencies: in power, power-weighted carrier");
}

// The MN -> muscle -> wing DOF table of the two networks.
void print_table() {
  struct Count {
    int l = 0, r = 0, other = 0;
    std::set<std::string> types, targets, dofs;
  };
  std::map<std::string, std::array<Count, 2>> by_class;  // [male, female]
  for (int i = 0; i < kMnOutputRows; ++i) {
    const auto &row = kMnOutputs[i];
    if (std::strcmp(row.effector, "wing") != 0)
      continue;
    const int net = std::strcmp(row.dataset, "malecns") == 0 ? 0 : 1;
    const MnSpec spec = resolve_label(row.label);
    const std::string cls = spec.flight_class >= 0
                                ? kFlightMuscles[static_cast<std::size_t>(spec.flight_class)].name
                                : std::string(row.cls);
    Count &c = by_class[cls][static_cast<std::size_t>(net)];
    if (!spec.inert.empty())
      ++c.other;
    else if (spec.side == "right")
      ++c.r;
    else
      ++c.l;
    c.types.insert(row.cell_type);
    c.targets.insert(row.peripheral_target);
    if (*row.dofs)
      c.dofs.insert(row.dofs);
  }
  const auto &roles = song_roles();
  std::printf("\nMN -> muscle -> wing DOF (vendored kMnOutputs; counts L/R/inert)\n");
  std::printf(
      "| class | male types (L/R/inert) | female types (L/R/inert) | muscle | wing DOFs | "
      "flight effect | song role |\n|---|---|---|---|---|---|---|\n");
  for (std::size_t c = 0; c < kFlightMuscles.size(); ++c) {
    const auto &m = kFlightMuscles[c];
    const auto it = by_class.find(m.name);
    auto cell = [&](int net) {
      if (it == by_class.end())
        return std::string("none");
      const Count &k = it->second[static_cast<std::size_t>(net)];
      std::string t;
      for (const auto &s : k.types)
        t += (t.empty() ? "" : ", ") + s;
      char buf[64];
      std::snprintf(buf, sizeof buf, " (%d/%d/%d)", k.l, k.r, k.other);
      return (t.empty() ? std::string("none") : t) + buf;
    };
    std::string targets, dofs;
    if (it != by_class.end())
      for (int net = 0; net < 2; ++net) {
        for (const auto &s : it->second[static_cast<std::size_t>(net)].targets)
          if (targets.find(s) == std::string::npos)
            targets += (targets.empty() ? "" : ", ") + s;
        for (const auto &s : it->second[static_cast<std::size_t>(net)].dofs)
          if (dofs.find(s) == std::string::npos)
            dofs += (dofs.empty() ? "" : "; ") + s;
      }
    char effect[160];
    if (m.group == FlightGroup::power)
      std::snprintf(effect, sizeof effect, "power (beat amplitude via mean MN rate; 20 Hz full)");
    else if (m.group == FlightGroup::tension)
      std::snprintf(effect, sizeof effect, "beat frequency +%.0f %%", 100.0 * m.d_frequency_frac);
    else
      std::snprintf(
          effect, sizeof effect, "amp v/d %+g/%+g, dev v/d %+g/%+g, aoa d/u %+g/%+g deg, rot %+g%s",
          m.d_amp_ventral_deg, m.d_amp_dorsal_deg, m.d_dev_ventral_deg, m.d_dev_dorsal_deg,
          m.d_aoa_down_deg, m.d_aoa_up_deg, m.d_rotation_cycles, m.tonic ? " (tonic)" : "");
    std::string role;
    char buf[160];
    if (roles[c].extend > 0.0)
      role += "extends; ";
    if (roles[c].extend < 0.0)
      role += "folds; ";
    if (roles[c].stroke_rad != 0.0 || roles[c].deviation_rad != 0.0) {
      std::snprintf(buf, sizeof buf, "offset stroke %+.0f dev %+.0f deg (twitch -> ring); ",
                    degrees(roles[c].stroke_rad) * FlyWingMuscles::kSongCompliance,
                    degrees(roles[c].deviation_rad) * FlyWingMuscles::kSongCompliance);
      role += buf;
    }
    if (roles[c].sustain > 0.0)
      role += "sine gate; ";
    if (m.group == FlightGroup::tension) {
      std::snprintf(buf, sizeof buf, "hinge resonance +%.0f %%; ", 100.0 * m.d_frequency_frac);
      role += buf;
    }
    if (m.group == FlightGroup::power)
      role += "sine power (sub-flight); flight above 0.05; ";
    if (role.empty())
      role = "-";
    std::printf("| %s | %s | %s | %s | %s | %s | %s |\n", m.name, cell(0).c_str(), cell(1).c_str(),
                targets.c_str(), dofs.empty() ? "(power: both wings)" : dofs.c_str(), effect,
                role.c_str());
  }
}

}  // namespace

int main(int argc, char **argv) {
  const bool table = argc > 1 && std::strcmp(argv[1], "--table") == 0;
  test_labels();
  test_hear_mixing();
  test_silence();
  test_extension(true);
  test_extension(false);
  test_sine(true);
  test_sine(false);
  test_pulse(true, false);
  test_pulse(true, true);
  test_flight_unchanged(true);
  test_flight_unchanged(false);
  if (table)
    print_table();
  std::printf("\n%s (%d failed checks)\n", failures ? "FAILED" : "all checks passed", failures);
  return failures ? 1 : 0;
}
