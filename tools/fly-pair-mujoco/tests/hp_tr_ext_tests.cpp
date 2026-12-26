// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// The CTr depression-limit hair-plate channel hp_<leg>_tr_ext (v21 part 1, estimated;
// vendor/se/LOCAL_CHANGES.md). Standalone: no MuJoCo.
//   A. The table: 332 groups; the six tr_ext groups are appended after the 326 of d6, whose
//      indices are unchanged; no confidence string claims a TrHP5 flexion limit.
//   B. Resolution: per-afferent tr_flex and tr_ext labels of every leg resolve to hair-plate
//      channels on that leg's CTr pitch, tr_flex sign -1 and tr_ext sign +1, the same two set
//      points (0.6, 0.85) and r_max (150 Hz).
//   C. Transduction over the whole CTr range: tr_ext = r_max sigmoid((x - lo) / 0.05) with x
//      the depression fraction of the neutral-to-max span, tr_flex the same on the
//      neutral-to-min (levation) span; silent at neutral; tr_ext rises with depression and
//      tr_flex with levation; another leg's channels do not move.
//   g++ -std=c++20 -O2 -Wall -Wextra -I.. -I../vendor/se hp_tr_ext_tests.cpp -o hp_tr_ext_tests
// Exits non-zero on a failed check.

#include <cmath>
#include <cstdio>
#include <string>
#include <vector>

#include "fly_senses.hpp"

using namespace nm_webots::fly;

namespace {

int failures = 0;
const char *const kLegs[6] = {"lf", "lm", "lh", "rf", "rm", "rh"};

void check(bool ok, const std::string &what) {
  std::printf("  [%s] %s\n", ok ? "ok" : "FAIL", what.c_str());
  if (!ok)
    ++failures;
}

int group_index(const std::string &name) {
  for (int g = 0; g < kSenseGroupCount; ++g)
    if (name == kSenseGroups[g].group)
      return g;
  return -1;
}

void test_table() {
  std::printf("A. table\n");
  check(kSenseGroupCount == 332, "332 groups (326 + 6)");
  bool appended = true;
  for (int i = 0; i < 6; ++i)
    appended &= group_index(std::string("hp_") + kLegs[i] + "_tr_ext") == 326 + i;
  check(appended, "hp_<leg>_tr_ext are groups 326-331 in leg order");
  check(group_index("feco_lf_claw_flex") == 0 && group_index("hp_lf_cx_pro") == 5 &&
            group_index("hp_lf_tr_flex") == 7 && group_index("hp_rh_tr_flex") == 171 &&
            group_index("orn_rant_or65a") == 325,
        "d6 group indices unchanged (spot checks)");
  bool no_trhp5 = true;
  for (int g = 0; g < kSenseGroupCount; ++g)
    no_trhp5 &= std::string(kSenseGroups[g].confidence).find("TrHP5") == std::string::npos;
  check(no_trhp5, "no confidence string names a TrHP5 limit");
}

std::vector<std::string> labels() {
  std::vector<std::string> l;
  int id = 100;
  for (const char *leg : kLegs)
    for (const char *f : {"tr_flex", "tr_ext"})
      for (int k = 0; k < 2; ++k)
        l.push_back("dros_s_hp_" + std::string(leg) + "_" + f + "_" + std::to_string(k) + "@" +
                    std::to_string(id++));
  return l;
}

void test_resolution(const FlySenses &s, const std::vector<std::string> &l) {
  std::printf("B. resolution\n");
  check(s.mapped() == l.size() && s.unknown().empty(), "every tr_flex and tr_ext label resolves");
  bool ok = true;
  for (std::size_t i = 0; i < l.size(); ++i) {
    const auto &ch = s.channels()[i];
    const int leg = static_cast<int>(i / 4);
    const bool ext = (i / 2) % 2 == 1;
    const int k = static_cast<int>(i % 2);
    ok &= ch.organ == Organ::hair_plate && ch.leg == leg &&
          ch.dof == dof_index(std::string(kLegs[leg]) + "_ctr_pitch") &&
          ch.sign == (ext ? 1 : -1) &&
          ch.k == k && std::fabs(ch.lo - (k == 0 ? 0.6 : 0.85)) < 1e-12 && ch.r_max == 150.0 &&
          ch.leader == -1;
  }
  check(ok, "CTr pitch of the own leg; tr_flex sign -1, tr_ext sign +1; set points 0.6 / 0.85; "
            "150 Hz");
}

void test_transduction(FlySenses &s) {
  std::printf("C. transduction over the CTr range\n");
  std::vector<double> q(kDofCount), qd(kDofCount, 0.0), tq(kDofCount, 0.0);
  for (int d = 0; d < kDofCount; ++d)
    q[static_cast<std::size_t>(d)] = kDofs[d].neutral_rad;
  FlySenseInput in;
  in.dt_model_ms = 0.0625;
  in.q = q.data();
  in.qdot = qd.data();
  in.torque = tq.data();
  double worst = 0.0, at_neutral = 0.0;
  bool monotone = true, others_still = true, ext_high = true, flex_high = true;
  for (int leg = 0; leg < 6; ++leg) {
    const int d = dof_index(std::string(kLegs[leg]) + "_ctr_pitch");
    const auto &D = kDofs[d];
    double prev_ext = -1.0, prev_flex = 1e9;
    for (int j = 0; j <= 200; ++j) {
      const double qq = D.min_rad + (D.max_rad - D.min_rad) * j / 200.0;
      q[static_cast<std::size_t>(d)] = qq;
      s.update(in);
      for (int c = 0; c < 4; ++c) {
        const auto &ch = s.channels()[static_cast<std::size_t>(4 * leg + c)];
        const bool ext = c >= 2;
        const double x = ext ? (qq - D.neutral_rad) / (D.max_rad - D.neutral_rad)
                             : (D.neutral_rad - qq) / (D.neutral_rad - D.min_rad);
        const double want = 150.0 * sigmoid((x - ch.lo) / 0.05);
        worst = std::max(worst, std::fabs(ch.rate - want));
      }
      const double e0 = s.channels()[static_cast<std::size_t>(4 * leg + 2)].rate;
      const double f0 = s.channels()[static_cast<std::size_t>(4 * leg)].rate;
      monotone &= e0 >= prev_ext - 1e-12 && f0 <= prev_flex + 1e-12;
      prev_ext = e0;
      prev_flex = f0;
      // another leg's CTr channels stay at their neutral rates
      const int other = (leg + 3) % 6;
      for (int c = 0; c < 4; ++c)
        others_still &= s.channels()[static_cast<std::size_t>(4 * other + c)].rate < 1e-2;
    }
    // full depression: tr_ext both set points well above half rate, tr_flex silent
    q[static_cast<std::size_t>(d)] = D.max_rad;
    s.update(in);
    ext_high &= s.channels()[static_cast<std::size_t>(4 * leg + 2)].rate > 140.0 &&
                s.channels()[static_cast<std::size_t>(4 * leg + 3)].rate > 140.0 &&
                s.channels()[static_cast<std::size_t>(4 * leg)].rate < 1e-2;
    // full levation: the mirror
    q[static_cast<std::size_t>(d)] = D.min_rad;
    s.update(in);
    flex_high &= s.channels()[static_cast<std::size_t>(4 * leg)].rate > 140.0 &&
                 s.channels()[static_cast<std::size_t>(4 * leg + 1)].rate > 140.0 &&
                 s.channels()[static_cast<std::size_t>(4 * leg + 2)].rate < 1e-2;
    q[static_cast<std::size_t>(d)] = D.neutral_rad;
    s.update(in);
    for (int c = 0; c < 4; ++c)
      at_neutral = std::max(at_neutral, s.channels()[static_cast<std::size_t>(4 * leg + c)].rate);
  }
  std::printf("  largest |rate - r_max sigmoid((x - lo) / 0.05)| %.3g Hz; largest rate at neutral "
              "%.3g Hz\n",
              worst, at_neutral);
  check(worst < 1e-9, "rates follow the set-point sigmoid on each direction's own span");
  check(at_neutral < 1e-2, "silent at neutral");
  check(monotone, "tr_ext rises with depression, tr_flex with levation");
  check(ext_high, "full depression: tr_ext fires, tr_flex silent");
  check(flex_high, "full levation: tr_flex fires, tr_ext silent");
  check(others_still, "another leg's channels do not move");
}

}  // namespace

int main() {
  test_table();
  const auto l = labels();
  FlySenses s;
  s.configure(l, false);
  test_resolution(s, l);
  test_transduction(s);
  FlySenses m;
  m.configure(l, true);
  check(m.mapped() == l.size(), "the male resolves the same labels");
  std::printf("%s (%d failed)\n", failures ? "FAILED" : "all passed", failures);
  return failures ? 1 : 0;
}
