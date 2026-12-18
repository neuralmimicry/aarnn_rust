// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Tests of the compound eye (fly_compound_eye.hpp):
//   - sRGB decoding;
//   - the ommatidium lattice: 721 unit axes per eye, nearest-neighbour spacing of the
//     NeuroMechFly v2 eye (~4.2-4.6 deg), right eye the sagittal mirror of the left;
//   - parsing the kept ommatidia from eye channel labels;
//   - sampling an in-memory MJCF scene: a dark box in front of a head with two eye
//     cameras is seen by exactly the ommatidia whose axes intersect it (analytic ray-box
//     test), and is counted as "the other fly" when its body has the other prefix;
//   - pooling: with every ommatidium kept the output is the raw sample, and a kept
//     ommatidium of a reduced set gets the mean over its Voronoi cell;
//   - per-individual lattice files: head-frame axes written from the compiled table load
//     back to the same camera axes, an eye with extra ommatidia keeps and samples them
//     (one aimed at the box sees it), FlySenses lights a channel only when its eye has
//     that ommatidium, and malformed files are refused.
//
// build (one line): M=mujoco-3.17.0; g++ -O2 -std=c++17 -Wall -Wextra
//   -I tools/fly-pair-mujoco/vendor/se -I tools/fly-pair-mujoco -I $M/include
//   tools/fly-pair-mujoco/tests/compound_eye_tests.cpp -o compound_eye_tests
//   -L $M/lib -lmujoco -Wl,-rpath,$M/lib

#include <mujoco/mujoco.h>

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <string>
#include <unistd.h>
#include <vector>

#include "fly_compound_eye.hpp"
#include "fly_senses.hpp"

using namespace nm_fly_eye;

namespace {

int failures = 0;
void check(bool ok, const std::string &what) {
  std::printf("  [%s] %s\n", ok ? "ok" : "FAIL", what.c_str());
  if (!ok)
    ++failures;
}

void test_srgb() {
  std::printf("sRGB decoding\n");
  check(srgb_to_linear(0.0f) == 0.0f, "0 -> 0");
  check(std::fabs(srgb_to_linear(1.0f) - 1.0f) < 1e-6f, "1 -> 1");
  check(std::fabs(srgb_to_linear(0.5f) - 0.21404f) < 1e-4f, "0.5 -> 0.2140");
  bool mono = true;
  for (int i = 1; i < 256; ++i)
    mono &= srgb_to_linear(i / 255.0f) > srgb_to_linear((i - 1) / 255.0f);
  check(mono, "strictly increasing over the 8-bit range");
  const float lo = srgb_to_linear(0.04045f), hi = srgb_to_linear(0.04046f);
  check(std::fabs(hi - lo) < 1e-5f, "continuous at the linear-segment knee");
}

void test_lattice() {
  std::printf("ommatidium lattice\n");
  check(kOmmatidiumCount == 721, "721 ommatidia per eye (NeuroMechFly v2)");
  double worst = 0.0;
  for (int i = 0; i < kOmmatidiumCount; ++i) {
    const double *d = kOmmatidia[i].dir;
    worst = std::max(worst, std::fabs(std::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) - 1.0));
  }
  check(worst < 1e-6, "unit axes");
  std::vector<double> nn(kOmmatidiumCount, 180.0);
  for (int i = 0; i < kOmmatidiumCount; ++i)
    for (int j = 0; j < kOmmatidiumCount; ++j) {
      if (i == j)
        continue;
      const double *a = kOmmatidia[i].dir, *b = kOmmatidia[j].dir;
      const double c = std::clamp(a[0] * b[0] + a[1] * b[1] + a[2] * b[2], -1.0, 1.0);
      nn[static_cast<std::size_t>(i)] = std::min(nn[static_cast<std::size_t>(i)], std::acos(c) * 180.0 / M_PI);
    }
  std::vector<double> s = nn;
  std::nth_element(s.begin(), s.begin() + static_cast<long>(s.size() / 2), s.end());
  const double median = s[s.size() / 2];
  std::printf("  median nearest-neighbour angle %.2f deg\n", median);
  check(median > 4.0 && median < 4.8, "median spacing ~4.2-4.6 deg (acceptance 4.5 deg FWHM)");
  bool mirror = true;
  for (int i = 0; i < kOmmatidiumCount; ++i) {
    double l[3], r[3];
    axis_in_camera(0, i, l);
    axis_in_camera(1, i, r);
    mirror &= r[0] == -l[0] && r[1] == l[1] && r[2] == l[2];
    const double n = std::sqrt(l[0] * l[0] + l[1] * l[1] + l[2] * l[2]);
    mirror &= std::fabs(n - 1.0) < 1e-6;
  }
  check(mirror, "right-eye camera axes are the sagittal mirror of the left (unit length)");
  int pale = 0;
  for (int i = 0; i < kOmmatidiumCount; ++i)
    pale += kOmmatidia[i].pale ? 1 : 0;
  std::printf("  pale ommatidia %d of %d (%.0f %%)\n", pale, kOmmatidiumCount,
              100.0 * pale / kOmmatidiumCount);
  check(pale > 0.2 * kOmmatidiumCount && pale < 0.45 * kOmmatidiumCount,
        "pale:yellow near 30:70 (Wardill et al. 2012)");
}

void test_kept() {
  std::printf("kept ommatidia from labels\n");
  const std::vector<std::string> labels = {
      "dros_s_eye_l_000_r16", "dros_s_eye_l_000_r7", "dros_s_eye_l_005_r8", "dros_s_eye_r_720_r16",
      "dros_s_eye_x_001_r16", "dros_s_eye_l_999_r16", "dros_s_eye_l",       "dros_s_feco_lf_claw_flex_0"};
  const auto k = kept_ommatidia(labels);
  check(k[0] == std::vector<int>({0, 5}), "left eye keeps 0 and 5 (duplicates merged)");
  check(k[1] == std::vector<int>({720}), "right eye keeps 720");
  const auto none = kept_ommatidia({"dros_s_jo_l_a_0"});
  check(none[0].empty() && none[1].empty(), "no eye labels: nothing kept");
}

// A head with two forward-looking eye cameras and a dark box ahead; light grey floor far
// below so most rays hit sky or floor.
const char *kScene = R"(
<mujoco>
  <visual><headlight ambient="0.3 0.3 0.3" diffuse="0 0 0"/></visual>
  <worldbody>
    <light pos="0 0 1" dir="0 0 -1" diffuse="0.6 0.6 0.6"/>
    <body name="t_head" pos="0 0 0.5">
      <geom type="sphere" size="0.002" rgba="1 0 0 1"/>
      <camera name="t_l_eye_cam" pos="0 0.001 0" xyaxes="0 -1 0 0 0 1"/>
      <camera name="t_r_eye_cam" pos="0 -0.001 0" xyaxes="0 -1 0 0 0 1"/>
    </body>
    <body name="o_box" pos="0.05 0 0.5">
      <geom type="box" size="0.002 0.012 0.008" rgba="0.05 0.05 0.05 1"/>
    </body>
  </worldbody>
</mujoco>
)";

// Ray (origin p, unit direction v) against the axis-aligned box centre c, half sizes h.
bool hits_box(const double p[3], const double v[3], const double c[3], const double h[3]) {
  double t0 = 0.0, t1 = 1e9;
  for (int k = 0; k < 3; ++k) {
    const double lo = c[k] - h[k] - p[k], hi = c[k] + h[k] - p[k];
    if (std::fabs(v[k]) < 1e-12) {
      if (lo > 0.0 || hi < 0.0)
        return false;
      continue;
    }
    double a = lo / v[k], b = hi / v[k];
    if (a > b)
      std::swap(a, b);
    t0 = std::max(t0, a);
    t1 = std::min(t1, b);
  }
  return t0 <= t1;
}

void test_scene() {
  std::printf("sampling an MJCF scene\n");
  mjVFS vfs;
  mj_defaultVFS(&vfs);
  if (mj_addBufferVFS(&vfs, "scene.xml", kScene, static_cast<int>(std::strlen(kScene))) != 0) {
    check(false, "load scene into the VFS");
    return;
  }
  char err[512] = "";
  mjModel *m = mj_loadXML("scene.xml", &vfs, err, sizeof err);
  mj_deleteVFS(&vfs);
  if (!m) {
    std::printf("  %s\n", err);
    check(false, "compile the test scene");
    return;
  }
  mjData *d = mj_makeData(m);
  mj_forward(m, d);
  EyeScene scene;
  scene.configure(m);

  std::vector<std::string> all;
  for (const char *s : {"l", "r"})
    for (int i = 0; i < kOmmatidiumCount; ++i) {
      char b[40];
      std::snprintf(b, sizeof b, "dros_s_eye_%s_%03d_r16", s, i);
      all.emplace_back(b);
    }
  FlyCompoundEye eye;
  check(eye.configure(m, "t_", "o_", all), "configure with all 1442 eye channels");
  eye.sample(m, d, scene);

  const double box_c[3] = {0.05, 0.0, 0.5}, box_h[3] = {0.002, 0.012, 0.008};
  int predicted = 0, agree = 0, other_pred[2] = {0, 0};
  double dark_mean = 0.0, light_mean = 0.0;
  int nd = 0, nl = 0;
  for (int s = 0; s < 2; ++s) {
    const int cam = mj_name2id(m, mjOBJ_CAMERA, s == 0 ? "t_l_eye_cam" : "t_r_eye_cam");
    const mjtNum *R = d->cam_xmat + 9 * cam, *P = d->cam_xpos + 3 * cam;
    const float *rgb = eye.rgb(s);
    for (int i = 0; i < kOmmatidiumCount; ++i) {
      double c[3], v[3], p[3] = {P[0], P[1], P[2]};
      axis_in_camera(s, i, c);
      for (int r = 0; r < 3; ++r)
        v[r] = R[3 * r] * c[0] + R[3 * r + 1] * c[1] + R[3 * r + 2] * c[2];
      const bool hit = hits_box(p, v, box_c, box_h);
      const float lum = 0.5f * (rgb[3 * i + 1] + rgb[3 * i + 2]);
      const bool dark = lum < 0.2f;
      predicted += hit;
      other_pred[s] += hit;
      agree += hit == dark;
      if (hit) {
        dark_mean += lum;
        ++nd;
      } else {
        light_mean += lum;
        ++nl;
      }
    }
  }
  std::printf("  box predicted in %d ommatidia (L %d, R %d); eye counted other L %d R %d; "
              "mean luminance on box %.3f, elsewhere %.3f\n",
              predicted, other_pred[0], other_pred[1], eye.last_other(0), eye.last_other(1),
              nd ? dark_mean / nd : 0.0, nl ? light_mean / nl : 0.0);
  check(predicted > 10, "the box covers a patch of the visual field");
  check(agree >= 2 * kOmmatidiumCount - 2,
        "dark exactly where an axis meets the box (at most 2 edge disagreements)");
  check(std::abs(eye.last_other(0) - other_pred[0]) <= 1 && std::abs(eye.last_other(1) - other_pred[1]) <= 1,
        "box counted as the other fly in the ommatidia that see it");
  check(eye.frames() == 1 && eye.rays() >= 2 * kOmmatidiumCount, "one frame, at least one ray per ommatidium");
  bool identity = true;
  for (int s = 0; s < 2; ++s)
    for (int k = 0; k < 3 * kOmmatidiumCount; ++k)
      identity &= eye.rgb(s)[k] == eye.raw(s)[k];
  check(identity, "all ommatidia kept: output is the raw sample");

  // reduced set: every 7th ommatidium of the left eye
  std::vector<std::string> few;
  std::vector<int> kept;
  for (int i = 0; i < kOmmatidiumCount; i += 7) {
    char b[40];
    std::snprintf(b, sizeof b, "dros_s_eye_l_%03d_r16", i);
    few.emplace_back(b);
    kept.push_back(i);
  }
  FlyCompoundEye eye2;
  eye2.configure(m, "t_", "o_", few);
  eye2.sample(m, d, scene);
  double worst = 0.0;
  for (int j = 0; j < static_cast<int>(kept.size()); ++j) {
    double acc[3] = {0, 0, 0};
    int n = 0;
    for (int i = 0; i < kOmmatidiumCount; ++i) {
      double best = -2.0;
      int owner = -1;
      for (int q = 0; q < static_cast<int>(kept.size()); ++q) {
        const double *a = kOmmatidia[i].dir, *b = kOmmatidia[kept[q]].dir;
        const double c = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        if (c > best) {
          best = c;
          owner = q;
        }
      }
      if (owner != j)
        continue;
      for (int c = 0; c < 3; ++c)
        acc[c] += eye2.raw(0)[3 * i + c];
      ++n;
    }
    for (int c = 0; c < 3; ++c)
      worst = std::max(worst, std::fabs(acc[c] / std::max(1, n) - eye2.rgb(0)[3 * kept[j] + c]));
  }
  check(worst < 1e-5, "reduced set: each kept ommatidium is the mean of its Voronoi cell");
  mj_deleteData(d);
  mj_deleteModel(m);
}

// Head-frame lattice file for the compiled table on prefix's cameras, plus `extra` more
// left-eye ommatidia (head-frame unit axes).
std::string write_lattice(const mjModel *m, const std::string &prefix, const std::string &path,
                          const std::vector<std::array<double, 3>> &extra, bool bad_ids = false) {
  nlohmann::json doc = {{"schema", "aarnn-ommatidia-lattice-v2"}, {"eyes", nlohmann::json::array()}};
  for (int s = 0; s < 2; ++s) {
    const int c = mj_name2id(m, mjOBJ_CAMERA, (prefix + (s ? "r_eye_cam" : "l_eye_cam")).c_str());
    mjtNum R[9];
    mju_quat2Mat(R, m->cam_quat + 4 * c);
    nlohmann::json om = nlohmann::json::array();
    auto add = [&](int id, const double *h, bool pale) {
      om.push_back({{"id", id}, {"az_rad", std::atan2(h[1], h[0])},
                    {"el_rad", std::asin(std::clamp(h[2], -1.0, 1.0))}, {"pale", pale}});
    };
    for (int i = 0; i < kOmmatidiumCount; ++i) {
      double cam[3], h[3];
      axis_in_camera(s, i, cam);
      for (int r = 0; r < 3; ++r)
        h[r] = R[3 * r] * cam[0] + R[3 * r + 1] * cam[1] + R[3 * r + 2] * cam[2];
      add(bad_ids && i == 5 ? 7 : i, h, kOmmatidia[i].pale);
    }
    if (s == 0)
      for (std::size_t e = 0; e < extra.size(); ++e)
        add(kOmmatidiumCount + static_cast<int>(e), extra[e].data(), true);
    doc["eyes"].push_back({{"side", s ? "right" : "left"}, {"ommatidia", om}});
  }
  std::ofstream(path) << doc.dump();
  return path;
}

void test_lattice_file() {
  std::printf("per-individual lattice files\n");
  mjVFS vfs;
  mj_defaultVFS(&vfs);
  mj_addBufferVFS(&vfs, "scene.xml", kScene, static_cast<int>(std::strlen(kScene)));
  char err[512] = "";
  mjModel *m = mj_loadXML("scene.xml", &vfs, err, sizeof err);
  mj_deleteVFS(&vfs);
  if (!m) {
    check(false, "compile the test scene");
    return;
  }
  mjData *d = mj_makeData(m);
  mj_forward(m, d);
  const char *tmp = std::getenv("TMPDIR");
  const std::string dir = std::string(tmp && *tmp ? tmp : "/tmp") + "/compound_eye_tests_" + std::to_string(getpid());
  const std::string base = dir + "_base.json", ext = dir + "_ext.json", bad = dir + "_bad.json";
  // round trip of the compiled table through head-frame az/el
  write_lattice(m, "t_", base, {});
  EyeLattice L;
  std::string e;
  check(EyeLattice::load(m, "t_", base, &L, &e), "load a lattice file " + e);
  const EyeLattice C = EyeLattice::compiled();
  double worst = 0.0;
  bool pale_same = true;
  for (int s = 0; s < 2; ++s) {
    for (std::size_t k = 0; k < C.dir[static_cast<std::size_t>(s)].size(); ++k)
      worst = std::max(worst, std::fabs(L.dir[static_cast<std::size_t>(s)][k] - C.dir[static_cast<std::size_t>(s)][k]));
    pale_same &= L.pale[static_cast<std::size_t>(s)] == C.pale[static_cast<std::size_t>(s)];
  }
  check(L.count(0) == 721 && L.count(1) == 721, "721 + 721 ommatidia");
  check(worst < 1e-12, "camera axes equal the compiled table's (max diff " + std::to_string(worst) + ")");
  check(pale_same, "pale flags equal the compiled table's");
  // one extra left ommatidium aimed at the box centre (head frame: the box is ahead, +x)
  const double to_box[3] = {1.0, -0.001 / 0.05, 0.0};
  const double nb = std::sqrt(to_box[0] * to_box[0] + to_box[1] * to_box[1]);
  write_lattice(m, "t_", ext, {{to_box[0] / nb, to_box[1] / nb, 0.0}});
  EyeLattice X;
  check(EyeLattice::load(m, "t_", ext, &X, &e) && X.count(0) == 722 && X.count(1) == 721,
        "an eye with an extra ommatidium: 722 + 721");
  std::vector<std::string> labels;
  for (const char *s : {"l", "r"})
    for (int i = 0; i < kOmmatidiumCount; ++i) {
      char b[40];
      std::snprintf(b, sizeof b, "dros_s_eye_%s_%03d_r16", s, i);
      labels.emplace_back(b);
    }
  labels.emplace_back("dros_s_eye_l_721_r16");
  check(kept_ommatidia(labels)[0].size() == 721, "label 721 is not kept by the compiled table");
  check(kept_ommatidia(labels, {722, 721})[0].size() == 722, "label 721 is kept by the 722 eye");
  EyeScene scene;
  scene.configure(m);
  FlyCompoundEye eye;
  eye.configure(m, "t_", "o_", labels, X);
  check(eye.count(0) == 722 && eye.kept()[0].size() == 722, "eye configured with 722 left ommatidia");
  eye.sample(m, d, scene);
  const float *c721 = eye.rgb(0) + 3 * 721;
  check(c721[0] < 0.1f && c721[1] < 0.1f && c721[2] < 0.1f,
        "the extra ommatidium samples (it sees the dark box)");
  // FlySenses: the channel of ommatidium 721 sees light only when its eye has it
  for (int with = 0; with < 2; ++with) {
    nm_webots::fly::FlySenses senses;
    if (with)
      senses.set_eye_ommatidia(X.pale);
    senses.configure({"dros_s_eye_l_721_r16", "dros_s_eye_l_0721_r9", "dros_s_eye_x_721_r16"}, false);
    const auto &ch = senses.channels();
    check(ch.size() == 3 && (ch[0].ommatidium == 721) == (with == 1) && senses.unknown().size() == 2,
          with ? "FlySenses: channel 721 mapped on the 722 eye (malformed eye labels unknown)"
               : "FlySenses: channel 721 dark on the compiled eye (malformed eye labels unknown)");
  }
  write_lattice(m, "t_", bad, {}, true);
  const bool refused = !EyeLattice::load(m, "t_", bad, &X, &e);
  check(refused, "ids out of order are refused (" + e + ")");
  check(!EyeLattice::load(m, "t_", dir + "_missing.json", &X, &e), "a missing file is refused");
  for (const auto &f : {base, ext, bad})
    std::remove(f.c_str());
  mj_deleteData(d);
  mj_deleteModel(m);
}

}  // namespace

int main() {
  test_srgb();
  test_lattice();
  test_kept();
  test_scene();
  test_lattice_file();
  std::printf("\n%s (%d failed)\n", failures ? "FAILED" : "all compound-eye tests passed", failures);
  return failures ? 1 : 0;
}
