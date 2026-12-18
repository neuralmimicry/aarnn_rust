// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Unit and stimulus tests of the fly-pair hearing (fly_song_field.hpp, Johnston's organ in
// fly_senses.hpp) and the volatile cVA (Or67d/Or65a). Standalone: no MuJoCo.
//   g++ -std=c++20 -O2 -I.. -I../vendor/se song_field_tests.cpp -o song_field_tests
// Prints the stimulus-response tables; exits non-zero on a failed check.

#include <array>
#include <cmath>
#include <cstdio>
#include <string>
#include <vector>

#include "fly_song_field.hpp"

using namespace nm_webots::fly;

namespace {

int failures = 0;
void check(bool ok, const char *what) {
  if (!ok) {
    ++failures;
    std::printf("FAIL: %s\n", what);
  }
}
bool near(double a, double b, double rel) { return std::abs(a - b) <= rel * std::abs(b); }

constexpr double kFemaleLengthMm = 2.5;  // body length, the "BL" of the tables
constexpr double kDtModelMs = 2.0;       // the world's 2 ms frame

// A fly hovering at the hover set point of its sex (no network: the class activations and
// the power at their hover values).
FlyWingMuscles hovering(bool male, double power = -1.0) {
  FlyWingMuscles w;
  w.set_sex(male);
  for (std::size_t c = 0; c < kFlightMuscles.size(); ++c)
    if (kFlightMuscles[c].group != FlightGroup::power)
      for (bool right : {false, true})
        w.set_activation(right, static_cast<int>(c), kFlightMuscles[c].hover_activation);
  w.set_power(power < 0.0 ? w.hover().power_excitation : power);
  return w;
}

// Spike rates (Hz) of each channel over `seconds` of real time at a constant input. After a
// configure() the first update primes every adaptation state at its steady state for
// `prime`; later calls continue from the current state.
std::vector<double> rates(FlySenses &s, const FlySenseInput &prime, const FlySenseInput &in,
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

// The emitter's wings (robot frame = world frame, real mm, emitter root at the origin);
// silent wings stay silent entries.
std::array<WingSound, 2> wings_of(const FlyWingMuscles &w, bool male, bool left_only = false) {
  std::array<WingSound, 2> out{};
  for (bool right : {false, true})
    if (!(left_only && right))
      out[right ? 1 : 0] = wing_sound(w.envelope(right), right, w.hover(), motor_body(male));
  return out;
}

using Carriers = std::array<double, kSoundCarriers>;
struct Heard {
  std::array<Carriers, 2> mm_s{}, hz{};
};
// What a receiver whose head sits at `head` (real mm), level and facing the emitter's
// root, hears at its two aristae (the world's hearing() with a yaw-only head frame).
Heard listen(const std::array<WingSound, 2> &src, const Vec3 &head, bool receiver_male) {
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

void test_dipole() {
  const Vec3 o{0, 0, 0}, z{0, 0, 1};
  const double D = 1000.0;
  for (double r : {1.0, 2.0, 5.0}) {
    const Vec3 on = dipole_velocity(o, z, D, Vec3{0, 0, r});
    const Vec3 side = dipole_velocity(o, z, D, Vec3{r, 0, 0});
    check(near(on[2], D / (2.0 * kPi * r * r * r), 1e-12), "dipole on axis = D/(2 pi r^3)");
    check(near(side[2], -D / (4.0 * kPi * r * r * r), 1e-12), "dipole broadside = -D/(4 pi r^3)");
    check(std::abs(on[0]) < 1e-12 && std::abs(side[0]) < 1e-12, "dipole: no transverse part");
  }
  const double r1 = v_norm(dipole_velocity(o, z, D, Vec3{0.6, 0.8, 1.0}));
  const double r2 = v_norm(dipole_velocity(o, z, D, Vec3{1.2, 1.6, 2.0}));
  check(near(r1 / r2, 8.0, 1e-9), "dipole falls as r^-3");
  // inside r_min the magnitude is clamped
  const double in1 = v_norm(dipole_velocity(o, z, D, Vec3{0, 0, 0.1}));
  check(near(in1, D / (2.0 * kPi * 0.8 * 0.8 * 0.8), 1e-12), "dipole clamped inside r_min");
}

void test_wing_sound() {
  FlyWingMuscles folded;
  folded.set_sex(false);
  check(!wing_sound(folded.envelope(false), false, folded.hover(), motor_body(false)).any(),
        "folded wing: no sound");
  const FlyWingMuscles f = hovering(false), m = hovering(true);
  const WingSound fl = wing_sound(f.envelope(false), false, f.hover(), motor_body(false));
  const WingSound fr = wing_sound(f.envelope(true), true, f.hover(), motor_body(false));
  const WingSound ml = wing_sound(m.envelope(false), false, m.hover(), motor_body(true));
  for (int k = 0; k < kSoundCarriers; ++k) {
    const auto kk = static_cast<std::size_t>(k);
    check(fl.moment_mm4_s[kk] > 0.0 && near(fl.moment_mm4_s[kk], fr.moment_mm4_s[kk], 1e-9),
          "hover: both wings sound, equally");
    // polar axes: the mirror image (x, -y, z), so the two wings add on the midline
    check(near(fl.axis[kk][0], fr.axis[kk][0], 1e-9) &&
              near(fl.axis[kk][1], -fr.axis[kk][1], 1e-9) &&
              near(fl.axis[kk][2], fr.axis[kk][2], 1e-9),
          "dipole axes mirror each other");
    check(near(v_norm(fl.axis[kk]), 1.0, 1e-9), "unit dipole axis");
  }
  check(near(fl.centre_real_mm[1], -fr.centre_real_mm[1], 1e-9) && fl.centre_real_mm[1] > 0.0,
        "wing sources mirror each other (left +y)");
  check(fl.axis[0][0] > 0.5, "fundamental along the stroke (fore-aft)");
  check(fl.axis[1][2] < -0.5, "second harmonic along the downwash");
  check(near(fl.hz[0], 218.0, 1e-9) && near(fl.hz[1], 436.0, 1e-9) && ml.hz[0] > fl.hz[0],
        "carriers = wingbeat and its harmonic; the male's beat is higher");
  // alpha 45 deg: harmonic / fundamental = 4 / (3 pi)
  check(near(fl.moment_mm4_s[1] / fl.moment_mm4_s[0], 4.0 / (3.0 * kPi), 1e-6),
        "harmonic share at 45 deg");
  // more power -> larger amplitude and beat -> louder
  const FlyWingMuscles f2 = hovering(false, 0.5);
  const WingSound fl2 = wing_sound(f2.envelope(false), false, f2.hover(), motor_body(false));
  check(fl2.moment_mm4_s[0] > fl.moment_mm4_s[0], "more flight power, louder wing");
  // the world's frame change: a yaw of 90 deg and an offset
  const double r90[9] = {0, -1, 0, 1, 0, 0, 0, 0, 1};
  const WingSound t = transformed(fl, r90, Vec3{10, 0, 0});
  check(near(t.centre_real_mm[0], 10.0 - fl.centre_real_mm[1], 1e-9) &&
            near(t.centre_real_mm[1], fl.centre_real_mm[0], 1e-9) &&
            near(t.axis[0][1], fl.axis[0][0], 1e-9),
        "transformed() rotates and offsets");
  std::printf(
      "wing sources (hover, per wing): female %.0f Hz D = %.0f mm^4/s along "
      "(%.2f, %.2f, %.2f) + %.0f Hz D = %.0f along (%.2f, %.2f, %.2f), centre (%.2f, "
      "%.2f, %.2f) mm; male %.0f Hz D = %.0f + %.0f Hz D = %.0f\n",
      fl.hz[0], fl.moment_mm4_s[0], fl.axis[0][0], fl.axis[0][1], fl.axis[0][2], fl.hz[1],
      fl.moment_mm4_s[1], fl.axis[1][0], fl.axis[1][1], fl.axis[1][2], fl.centre_real_mm[0],
      fl.centre_real_mm[1], fl.centre_real_mm[2], ml.hz[0], ml.moment_mm4_s[0], ml.hz[1],
      ml.moment_mm4_s[1]);
}

void test_band_gain() {
  check(near(jo_band_gain('a', 350.0), 1.0, 1e-12) && near(jo_band_gain('b', 150.0), 1.0, 1e-12),
        "JO bands peak at their centres");
  check(jo_band_gain('c', 200.0) == 0.0 && jo_band_gain('e', 200.0) == 0.0,
        "zones C/E take no sound");
  check(jo_band_gain('a', 0.0) == 0.0, "no carrier, no gain");
  std::printf("JO band gains   A     B     D\n");
  for (double hz : {100.0, 150.0, 218.0, 248.0, 350.0, 700.0})
    std::printf("  %4.0f Hz    %.2f  %.2f  %.2f\n", hz, jo_band_gain('a', hz),
                jo_band_gain('b', hz), jo_band_gain('d', hz));
}

std::vector<std::string> jo_labels() {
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

// JO rates of a receiver at 1, 2 and 5 body lengths from a hovering fly, against silence.
void test_jo_stimulus(bool emitter_male, bool left_only, const char *title) {
  const FlyWingMuscles w = hovering(emitter_male);
  const std::array<WingSound, 2> src = wings_of(w, emitter_male, left_only);
  const bool receiver_male = !emitter_male;
  FlySenses senses;
  const auto labels = jo_labels();
  senses.configure(labels, receiver_male);
  check(senses.mapped() == labels.size(), "all JO labels resolve");
  FlySenseInput quiet;
  quiet.dt_model_ms = kDtModelMs;
  const auto r0 = rates(senses, quiet, quiet, 2.0);
  std::printf("\n%s (receiver: %s; Hz, left antenna / right antenna)\n", title,
              receiver_male ? "male" : "female");
  std::printf("  %-8s %-6s %15s | %-11s %-11s %-11s %-11s %-11s | %-11s %-11s\n", "bearing", "dist",
              "u f / 2f mm/s", "A0", "A1", "B0", "B1", "D", "C0", "E0");
  auto row = [&](const char *bearing, const char *dist, double u, double u2,
                 const std::vector<double> &r) {
    // label order: per side a0 a1 b0 b1 c0 c1 e0 e1 d f (10 channels)
    auto pair = [&](int i) {
      static char buf[32];
      std::snprintf(buf, sizeof buf, "%5.0f/%-5.0f", r[static_cast<std::size_t>(i)],
                    r[static_cast<std::size_t>(10 + i)]);
      return std::string(buf);
    };
    std::printf("  %-8s %-6s %7.2f/%-7.2f | %s %s %s %s %s | %s %s\n", bearing, dist, u, u2,
                pair(0).c_str(), pair(1).c_str(), pair(2).c_str(), pair(3).c_str(), pair(8).c_str(),
                pair(4).c_str(), pair(6).c_str());
  };
  row("-", "silent", 0.0, 0.0, r0);
  struct Bearing {
    const char *name;
    double deg;
  };
  for (const Bearing b : {Bearing{"behind", 180.0}, Bearing{"side", 90.0}, Bearing{"front", 0.0}})
    for (double bl : {1.0, 2.0, 5.0}) {
      const double d = bl * kFemaleLengthMm, a = b.deg * kPi / 180.0;
      const Heard h = listen(src, Vec3{d * std::cos(a), d * std::sin(a), 0.0}, receiver_male);
      FlySenseInput in = quiet;
      in.sound_mm_s = h.mm_s;
      in.sound_hz = h.hz;
      senses.configure(labels, receiver_male);
      const auto r = rates(senses, in, in, 2.0);
      char dist[16];
      std::snprintf(dist, sizeof dist, "%.0f BL", bl);
      row(b.name, dist, std::max(h.mm_s[0][0], h.mm_s[1][0]), std::max(h.mm_s[0][1], h.mm_s[1][1]),
          r);
      if (bl == 1.0 && !left_only) {
        check(r[0] > r0[0] + 50.0 || r[10] > r0[10] + 50.0, "JO-A fires at 1 BL");
      }
      if (bl == 5.0) {
        check(std::abs(r[4] - r0[4]) < 1e-9 && std::abs(r[6] - r0[6]) < 1e-9,
              "C/E (static) ignore sound");
      }
    }
  // silence again: no response without a beating wing
  senses.configure(labels, receiver_male);
  const auto r1 = rates(senses, quiet, quiet, 2.0);
  for (std::size_t i = 0; i < r1.size(); ++i)
    check(std::abs(r1[i] - r0[i]) < 1.0, "silence restores the baseline");
}

std::vector<std::string> cva_labels() {
  std::vector<std::string> l;
  for (const char *side : {"lant", "rant"}) {
    for (int k = 0; k < 3; ++k)
      l.push_back(std::string("dros_s_orn_") + side + "_or67d_" + std::to_string(k));
    for (int k = 0; k < 2; ++k)
      l.push_back(std::string("dros_s_orn_") + side + "_or65a_" + std::to_string(k));
  }
  return l;
}

void test_cva() {
  // the arena's source text, through the world's parsers
  std::vector<std::string> unknown;
  const std::string text = "nm_odours: cva=5e-6";
  const OdourTable o = parse_odours(text, &unknown);
  const SubstanceTable s = parse_substances(text, &unknown);
  check(o.any && near(o.c[kCva], 5e-6, 1e-12) && unknown.empty(), "cva parses as an odour");
  check(!s.any, "an odour-only text leaves the cuticle table alone");
  check(std::string(kOdourNames[kCva]) == "cva", "odour name");
  FlySenses senses;
  const auto labels = cva_labels();
  senses.configure(labels, false);
  check(senses.mapped() == labels.size(), "Or67d/Or65a labels resolve");
  for (const auto &ch : senses.channels())
    check(ch.organ == Organ::orn && ch.odour == kCva, "Or67d/Or65a take cVA");
  // the world's field: c = strength / max(1 mm, r)
  const double strength = o.c[kCva];
  FlySenseInput clean;
  clean.dt_model_ms = kDtModelMs;
  clean.antenna_odour[0].any = clean.antenna_odour[1].any = true;
  std::printf(
      "\nOr67d / Or65a vs distance to the male's abdomen (female antenna, Hz; onset = "
      "first 0.5 s after cVA-free air, steady = 8-10 s)\n");
  std::printf("  %-8s %9s | %-17s %-17s %-17s | %-17s %-17s\n", "dist", "cVA", "Or67d_0", "Or67d_1",
              "Or67d_2", "Or65a_0", "Or65a_1");
  auto show = [&](const char *dist, double c, const std::vector<double> &on,
                  const std::vector<double> &st) {
    std::printf("  %-8s %9.2e |", dist, c);
    for (int i = 0; i < 5; ++i) {
      if (i == 3)
        std::printf(" |");
      std::printf(" %5.0f -> %-8.0f", on[static_cast<std::size_t>(i)],
                  st[static_cast<std::size_t>(i)]);
    }
    std::printf("\n");
  };
  {
    const auto on = rates(senses, clean, clean, 0.5);
    const auto st = rates(senses, clean, clean, 2.0);
    show("control", 0.0, on, st);
    check(near(st[0], 8.0, 0.1), "cVA-free control: spontaneous Or67d");
  }
  double prev = 1e9;
  for (double bl : {1.0, 2.0, 5.0, 10.0}) {
    const double r = bl * kFemaleLengthMm, c = strength / std::max(1.0, r);
    FlySenseInput in = clean;
    in.antenna_odour[0].c[kCva] = in.antenna_odour[1].c[kCva] = c;
    senses.configure(labels, false);  // cVA-free air first
    const auto on = rates(senses, clean, in, 0.5);
    rates(senses, in, in, 7.5);  // continue adapting
    const auto st = rates(senses, in, in, 2.0);
    char dist[16];
    std::snprintf(dist, sizeof dist, "%.0f BL", bl);
    show(dist, c, on, st);
    check(on[0] > 8.0 + 20.0, "Or67d responds to the male's cVA");
    check(on[0] < prev, "Or67d falls with distance");
    prev = on[0];
  }
}

}  // namespace

int main() {
  test_dipole();
  test_wing_sound();
  test_band_gain();
  test_jo_stimulus(true, false, "JO: a hovering MALE's flight tone (both wings)");
  test_jo_stimulus(false, false, "JO: a hovering FEMALE's flight tone (both wings)");
  test_jo_stimulus(true, true, "JO: one beating male wing (synthetic stimulus, hover kinematics)");
  test_cva();
  std::printf("\n%s (%d failed checks)\n", failures ? "FAILED" : "all checks passed", failures);
  return failures ? 1 : 0;
}
