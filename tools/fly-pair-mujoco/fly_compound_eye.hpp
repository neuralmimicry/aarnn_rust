// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Compound eyes for the MuJoCo fly pair: every ommatidium of both eyes samples the scene
// along its optical axis, and the photoreceptors (fly_senses.hpp) transduce the result.
//
// Lattice: the NeuroMechFly v2 eye (721 ommatidia per eye, acceptance 4.5 deg FWHM;
// fly_sense_tables.hpp), axes in the Webots eye-camera frame (x optical axis, y left,
// z up) and mounted on the MJCF eye cameras <prefix>{l,r}_eye_cam in the head. The right
// eye is the sagittal mirror of the left. One ray per ommatidium: the lattice spacing
// (about 4.6 deg) matches the acceptance angle, so one axial sample per facet is the
// eye's own sampling of the scene.
//
// Radiance: the hit surface's albedo (material colour times texture; planes sample their
// texture, other geoms its mean), Lambert-lit by the model's lights plus the headlight's
// ambient term, composited front to back through translucent geoms (wings, acrylic,
// syrup); rays that leave the scene see the skybox. The parts the NeuroMechFly eye
// cameras hide (kEyeHidden: thorax, head, rostrum, haustellum, front coxae) are looked
// through. Colours are linear (sRGB decoded); no shadows or speculars.
//
// Per-individual lattices (EyeLattice::load): each fly's eye can match its own connectome,
// one ommatidium per optic-lobe cartridge column (examples/fly_eye_lattice.rs writes them
// from a complete import). The file gives head-frame axes (az/el); they are turned into
// each eye camera's frame with this fly's camera mounts. Without a file the eye is the
// compiled NeuroMechFly table above (721 per eye).
//
// Pooling: complete connectome imports keep every neuron, so a network labels every
// ommatidium of the eye and each channel sees its own facet (the output is the raw sample).
// A network with fewer eye channels (an older column-reduced import, or a hand-made
// subset) gets, in each kept ommatidium's slot, the mean over the ommatidia nearest to it
// (its Voronoi cell on the eye), so a kept channel sees the patch it stands for.
// tests/compound_eye_tests.cpp covers the lattice, label parsing, sampling and pooling.
#pragma once

#include <mujoco/mujoco.h>

#include <algorithm>
#include <array>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <fstream>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "fly_sense_tables.hpp"

namespace nm_fly_eye {

using nm_webots::fly::kOmmatidia;
using nm_webots::fly::kOmmatidiumCount;

inline float srgb_to_linear(float c) {
  return c <= 0.04045f ? c / 12.92f : std::pow((c + 0.055f) / 1.055f, 2.4f);
}

// Ommatidium axis i of eye side (0 left, 1 right) in the MuJoCo camera frame (x right,
// y up, looking along -z). Webots camera (x optical, y left, z up): left eye
// (dx, dy, dz) -> (-dy, dz, -dx); the right eye is the mirror (dy -> -dy).
inline void axis_in_camera(int side, int i, double out[3]) {
  const double *w = kOmmatidia[i].dir;
  const double dy = side == 0 ? w[1] : -w[1];
  out[0] = -dy;
  out[1] = w[2];
  out[2] = -w[0];
}

// One fly's eye lattice: ommatidium axes in each eye camera's MuJoCo frame (3 per
// ommatidium) and the pale flags, per eye (0 left, 1 right).
struct EyeLattice {
  std::array<std::vector<double>, 2> dir;
  std::array<std::vector<char>, 2> pale;
  std::string source = "compiled NeuroMechFly table";

  int count(int s) const { return static_cast<int>(pale[static_cast<std::size_t>(s)].size()); }

  // The NeuroMechFly table: 721 per eye, the right eye the mirror of the left.
  static EyeLattice compiled() {
    EyeLattice L;
    for (int s = 0; s < 2; ++s) {
      const std::size_t S = static_cast<std::size_t>(s);
      L.dir[S].resize(3 * static_cast<std::size_t>(kOmmatidiumCount));
      L.pale[S].resize(static_cast<std::size_t>(kOmmatidiumCount));
      for (int i = 0; i < kOmmatidiumCount; ++i) {
        axis_in_camera(s, i, &L.dir[S][3 * static_cast<std::size_t>(i)]);
        L.pale[S][static_cast<std::size_t>(i)] = kOmmatidia[i].pale ? 1 : 0;
      }
    }
    return L;
  }

  // A lattice file ("aarnn-ommatidia-lattice-v1" or "-v2": per eye, ommatidia with ids
  // 0..n-1, head-frame az_rad/el_rad and pale), mounted on this fly's eye cameras
  // <prefix>{l,r}_eye_cam: camera axis = R^T x head axis, R the camera's orientation in
  // the head (as --dump-eye-lattice wrote the head axes).
  static bool load(const mjModel *m, const std::string &prefix, const std::string &path,
                   EyeLattice *out, std::string *err) {
    std::ifstream f(path);
    if (!f) {
      *err = "cannot read " + path;
      return false;
    }
    nlohmann::json doc;
    try {
      f >> doc;
    } catch (const std::exception &e) {
      *err = path + ": " + e.what();
      return false;
    }
    const std::string schema = doc.value("schema", "");
    if (schema.rfind("aarnn-ommatidia-lattice-v", 0) != 0 || !doc.contains("eyes")) {
      *err = path + ": not an aarnn-ommatidia-lattice file";
      return false;
    }
    EyeLattice L;
    L.source = path;
    bool seen[2] = {false, false};
    for (const auto &eye : doc["eyes"]) {
      const std::string side = eye.value("side", "");
      if (side != "left" && side != "right") {
        *err = path + ": eye side '" + side + "'";
        return false;
      }
      const int s = side == "left" ? 0 : 1;
      const std::size_t S = static_cast<std::size_t>(s);
      const std::string cn = prefix + (s == 0 ? "l_eye_cam" : "r_eye_cam");
      const int c = mj_name2id(m, mjOBJ_CAMERA, cn.c_str());
      if (c < 0) {
        *err = "no camera " + cn;
        return false;
      }
      mjtNum R[9];
      mju_quat2Mat(R, m->cam_quat + 4 * c);
      const auto &om = eye["ommatidia"];
      L.dir[S].assign(3 * om.size(), 0.0);
      L.pale[S].assign(om.size(), 0);
      for (std::size_t i = 0; i < om.size(); ++i) {
        if (om[i].value("id", -1) != static_cast<int>(i)) {
          *err = path + ": " + side + " ommatidium " + std::to_string(i) + ": ids must run 0..n-1";
          return false;
        }
        const double az = om[i].at("az_rad").get<double>(), el = om[i].at("el_rad").get<double>();
        const double h[3] = {std::cos(el) * std::cos(az), std::cos(el) * std::sin(az), std::sin(el)};
        for (int k = 0; k < 3; ++k)
          L.dir[S][3 * i + static_cast<std::size_t>(k)] = R[k] * h[0] + R[3 + k] * h[1] + R[6 + k] * h[2];
        L.pale[S][i] = om[i].value("pale", false) ? 1 : 0;
      }
      seen[s] = true;
    }
    if (!seen[0] || !seen[1]) {
      *err = path + ": needs a left and a right eye";
      return false;
    }
    *out = std::move(L);
    return true;
  }
};

// Eye channel labels dros_s_eye_{l|r}_{iii}_{r16|r7|r8}: the ommatidia a network keeps
// (ids below each eye's ommatidium count).
inline std::array<std::vector<int>, 2> kept_ommatidia(const std::vector<std::string> &labels,
                                                      std::array<int, 2> counts = {kOmmatidiumCount,
                                                                                   kOmmatidiumCount}) {
  std::array<std::vector<char>, 2> mark;
  mark[0].assign(static_cast<std::size_t>(counts[0]), 0);
  mark[1].assign(static_cast<std::size_t>(counts[1]), 0);
  const std::string pre = "dros_s_eye_";
  for (const auto &l : labels) {
    if (l.compare(0, pre.size(), pre) != 0 || l.size() < pre.size() + 6)
      continue;
    const char s = l[pre.size()];
    if ((s != 'l' && s != 'r') || l[pre.size() + 1] != '_')
      continue;
    const int i = std::atoi(l.c_str() + pre.size() + 2);
    const int side = s == 'l' ? 0 : 1;
    if (i >= 0 && i < counts[static_cast<std::size_t>(side)])
      mark[static_cast<std::size_t>(side)][static_cast<std::size_t>(i)] = 1;
  }
  std::array<std::vector<int>, 2> kept;
  for (int s = 0; s < 2; ++s)
    for (int i = 0; i < counts[static_cast<std::size_t>(s)]; ++i)
      if (mark[static_cast<std::size_t>(s)][static_cast<std::size_t>(i)])
        kept[static_cast<std::size_t>(s)].push_back(i);
  return kept;
}

// Surface appearance and lighting of a model, shared by every eye.
class EyeScene {
 public:
  void configure(const mjModel *m) {
    const int nt = m->ntex, ng = m->ngeom;
    tex_mean_.assign(static_cast<std::size_t>(nt), {1.0f, 1.0f, 1.0f});
    for (int t = 0; t < nt; ++t) {
      const int nc = m->tex_nchannel[t];
      const long n = static_cast<long>(m->tex_width[t]) * m->tex_height[t];
      if (nc < 3 || n <= 0)
        continue;
      const mjtByte *p = m->tex_data + m->tex_adr[t];
      double acc[3] = {0, 0, 0};
      for (long k = 0; k < n; ++k)
        for (int c = 0; c < 3; ++c)
          acc[c] += srgb_to_linear(p[k * nc + c] / 255.0f);
      for (int c = 0; c < 3; ++c)
        tex_mean_[static_cast<std::size_t>(t)][static_cast<std::size_t>(c)] =
            static_cast<float>(acc[c] / static_cast<double>(n));
    }
    geom_.assign(static_cast<std::size_t>(ng), GeomLook{});
    for (int g = 0; g < ng; ++g) {
      GeomLook &L = geom_[static_cast<std::size_t>(g)];
      const int mat = m->geom_matid[g];
      const float *rgba = mat >= 0 ? m->mat_rgba + 4 * mat : m->geom_rgba + 4 * g;
      for (int c = 0; c < 3; ++c)
        L.rgb[static_cast<std::size_t>(c)] = srgb_to_linear(rgba[c]);
      L.alpha = rgba[3];
      if (mat >= 0) {
        const int t = m->mat_texid[mat * mjNTEXROLE + mjTEXROLE_RGB];
        if (t >= 0 && m->tex_type[t] == mjTEXTURE_2D) {
          if (m->geom_type[g] == mjGEOM_PLANE && m->tex_nchannel[t] >= 3) {
            L.tex = t;  // sampled at the hit point
            L.uniform = m->mat_texuniform[mat] != 0;
            L.rep[0] = m->mat_texrepeat[2 * mat];
            L.rep[1] = m->mat_texrepeat[2 * mat + 1];
          } else {
            for (int c = 0; c < 3; ++c)
              L.rgb[static_cast<std::size_t>(c)] *= tex_mean_[static_cast<std::size_t>(t)][static_cast<std::size_t>(c)];
          }
        }
      }
    }
    // ambient: the headlight's ambient term plus every light's
    for (int c = 0; c < 3; ++c) {
      ambient_[static_cast<std::size_t>(c)] = m->vis.headlight.ambient[c];
      for (int l = 0; l < m->nlight; ++l)
        ambient_[static_cast<std::size_t>(c)] += m->light_ambient[3 * l + c];
    }
    // skybox: per-face means; the brightest face is the zenith, the darkest the nadir
    // (a builtin gradient), the rest the horizon
    sky_top_ = sky_horizon_ = sky_bottom_ = {0.7f, 0.72f, 0.75f};
    for (int t = 0; t < nt; ++t) {
      if (m->tex_type[t] != mjTEXTURE_SKYBOX || m->tex_nchannel[t] < 3)
        continue;
      const int w = m->tex_width[t], h = m->tex_height[t], nc = m->tex_nchannel[t];
      if (h != 6 * w)
        break;
      std::array<std::array<float, 3>, 6> face{};
      std::array<float, 6> lum{};
      const mjtByte *p = m->tex_data + m->tex_adr[t];
      for (int f = 0; f < 6; ++f) {
        double acc[3] = {0, 0, 0};
        const long n = static_cast<long>(w) * w;
        for (long k = 0; k < n; ++k)
          for (int c = 0; c < 3; ++c)
            acc[c] += srgb_to_linear(p[(f * n + k) * nc + c] / 255.0f);
        for (int c = 0; c < 3; ++c)
          face[static_cast<std::size_t>(f)][static_cast<std::size_t>(c)] = static_cast<float>(acc[c] / static_cast<double>(n));
        lum[static_cast<std::size_t>(f)] = face[static_cast<std::size_t>(f)][1];
      }
      const int top = static_cast<int>(std::max_element(lum.begin(), lum.end()) - lum.begin());
      const int bot = static_cast<int>(std::min_element(lum.begin(), lum.end()) - lum.begin());
      std::array<float, 3> hz{0, 0, 0};
      int nh = 0;
      for (int f = 0; f < 6; ++f)
        if (f != top && f != bot) {
          for (int c = 0; c < 3; ++c)
            hz[static_cast<std::size_t>(c)] += face[static_cast<std::size_t>(f)][static_cast<std::size_t>(c)];
          ++nh;
        }
      for (int c = 0; c < 3; ++c)
        hz[static_cast<std::size_t>(c)] /= static_cast<float>(std::max(1, nh));
      sky_top_ = face[static_cast<std::size_t>(top)];
      sky_bottom_ = face[static_cast<std::size_t>(bot)];
      sky_horizon_ = hz;
      break;
    }
  }

  // Linear radiance of geom g hit at point p (world) with unit normal n facing the viewer.
  void shade(const mjModel *m, const mjData *d, int g, const double p[3], const double n[3],
             float out[3]) const {
    const GeomLook &L = geom_[static_cast<std::size_t>(g)];
    float albedo[3] = {L.rgb[0], L.rgb[1], L.rgb[2]};
    if (L.tex >= 0) {
      const mjtNum *R = d->geom_xmat + 9 * g, *c = d->geom_xpos + 3 * g;
      const double q[3] = {p[0] - c[0], p[1] - c[1], p[2] - c[2]};
      const double lx = R[0] * q[0] + R[3] * q[1] + R[6] * q[2];
      const double ly = R[1] * q[0] + R[4] * q[1] + R[7] * q[2];
      double u, v;
      if (L.uniform) {
        u = lx * L.rep[0];
        v = ly * L.rep[1];
      } else {
        const mjtNum *sz = m->geom_size + 3 * g;
        u = (lx / (2.0 * std::max(1e-9, sz[0])) + 0.5) * L.rep[0];
        v = (ly / (2.0 * std::max(1e-9, sz[1])) + 0.5) * L.rep[1];
      }
      u -= std::floor(u);
      v -= std::floor(v);
      const int w = m->tex_width[L.tex], h = m->tex_height[L.tex], nc = m->tex_nchannel[L.tex];
      const int x = std::min(w - 1, static_cast<int>(u * w));
      const int y = std::min(h - 1, static_cast<int>((1.0 - v) * h));
      const mjtByte *px = m->tex_data + m->tex_adr[L.tex] + (static_cast<long>(y) * w + x) * nc;
      for (int k = 0; k < 3; ++k)
        albedo[k] *= srgb_to_linear(px[k] / 255.0f);
    }
    float light[3] = {ambient_[0], ambient_[1], ambient_[2]};
    for (int l = 0; l < m->nlight; ++l) {
      double ld[3];
      if (m->light_type[l] == mjLIGHT_DIRECTIONAL) {
        for (int k = 0; k < 3; ++k)
          ld[k] = -d->light_xdir[3 * l + k];
      } else {
        double r = 0.0;
        for (int k = 0; k < 3; ++k) {
          ld[k] = d->light_xpos[3 * l + k] - p[k];
          r += ld[k] * ld[k];
        }
        r = std::sqrt(std::max(1e-18, r));
        for (double &x : ld)
          x /= r;
      }
      const double ndl = n[0] * ld[0] + n[1] * ld[1] + n[2] * ld[2];
      if (ndl > 0.0)
        for (int k = 0; k < 3; ++k)
          light[k] += static_cast<float>(ndl) * m->light_diffuse[3 * l + k];
    }
    for (int k = 0; k < 3; ++k)
      out[k] = albedo[k] * light[k];
  }

  void sky(const double v[3], float out[3]) const {
    const double z = std::clamp(v[2], -1.0, 1.0);
    const auto &a = z >= 0.0 ? sky_top_ : sky_bottom_;
    const float t = static_cast<float>(std::fabs(z));
    for (int k = 0; k < 3; ++k)
      out[k] = sky_horizon_[static_cast<std::size_t>(k)] * (1.0f - t) + a[static_cast<std::size_t>(k)] * t;
  }

  float alpha(int g) const { return geom_[static_cast<std::size_t>(g)].alpha; }

 private:
  struct GeomLook {
    std::array<float, 3> rgb{1.0f, 1.0f, 1.0f};
    float alpha = 1.0f;
    int tex = -1;  // plane texture sampled at the hit point
    bool uniform = false;
    float rep[2] = {1.0f, 1.0f};
  };
  std::vector<std::array<float, 3>> tex_mean_;
  std::vector<GeomLook> geom_;
  std::array<float, 3> ambient_{0.2f, 0.2f, 0.2f};
  std::array<float, 3> sky_top_{}, sky_horizon_{}, sky_bottom_{};
};

// Both compound eyes of one fly.
class FlyCompoundEye {
 public:
  // prefix: the fly's body/camera prefix ("f_"); other: the other fly's prefix (its body
  // parts are counted as "the other fly" in the diagnostics). lattice: this fly's eye
  // (default: the compiled table). Returns false (eyes off) when the network keeps no eye
  // channel.
  bool configure(const mjModel *m, const std::string &prefix, const std::string &other,
                 const std::vector<std::string> &sens_labels,
                 const EyeLattice &lattice = EyeLattice::compiled()) {
    n_ = {lattice.count(0), lattice.count(1)};
    kept_ = kept_ommatidia(sens_labels, n_);
    if (kept_[0].empty() && kept_[1].empty())
      return false;
    head_ = mj_name2id(m, mjOBJ_BODY, (prefix + "head").c_str());
    for (int s = 0; s < 2; ++s) {
      const std::string cn = prefix + (s == 0 ? "l_eye_cam" : "r_eye_cam");
      cam_[s] = mj_name2id(m, mjOBJ_CAMERA, cn.c_str());
      if (cam_[s] < 0 || head_ < 0) {
        std::fprintf(stderr, "[eye] %s: no camera %s or head\n", prefix.c_str(), cn.c_str());
        std::exit(2);
      }
    }
    // looked-through parts (kEyeHidden: the NeuroMechFly eye cameras hide these)
    see_through_.assign(static_cast<std::size_t>(m->nbody), 0);
    for (const char *b : {"thorax", "head", "rostrum", "haustellum", "lf_coxa", "rf_coxa"}) {
      const int id = mj_name2id(m, mjOBJ_BODY, (prefix + b).c_str());
      if (id >= 0)
        see_through_[static_cast<std::size_t>(id)] = 1;
    }
    // the other fly: every body whose name starts with its prefix
    other_body_.assign(static_cast<std::size_t>(m->nbody), 0);
    for (int b = 0; b < m->nbody; ++b) {
      const char *nm = m->names + m->name_bodyadr[b];
      if (std::string(nm).compare(0, other.size(), other) == 0)
        other_body_[static_cast<std::size_t>(b)] = 1;
    }
    for (int s = 0; s < 2; ++s) {
      const int n = n_[static_cast<std::size_t>(s)];
      auto &dirs = dir_cam_[static_cast<std::size_t>(s)];
      dirs = lattice.dir[static_cast<std::size_t>(s)];
      // Voronoi pooling onto the kept ommatidia (angular nearest)
      auto &own = owner_[static_cast<std::size_t>(s)];
      own.assign(static_cast<std::size_t>(n), -1);
      const auto &k = kept_[static_cast<std::size_t>(s)];
      for (int i = 0; i < n && !k.empty(); ++i) {
        double best = -2.0;
        for (std::size_t j = 0; j < k.size(); ++j) {
          const double *a = &dirs[3 * static_cast<std::size_t>(i)],
                       *b = &dirs[3 * static_cast<std::size_t>(k[j])];
          const double c = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
          if (c > best) {
            best = c;
            own[static_cast<std::size_t>(i)] = static_cast<int>(j);
          }
        }
      }
      raw_[static_cast<std::size_t>(s)].assign(3 * static_cast<std::size_t>(n), 0.0f);
      out_[static_cast<std::size_t>(s)].assign(3 * static_cast<std::size_t>(n), 0.0f);
      world_dir_[static_cast<std::size_t>(s)].resize(3 * static_cast<std::size_t>(n));
      geomid_[static_cast<std::size_t>(s)].resize(static_cast<std::size_t>(n));
      dist_[static_cast<std::size_t>(s)].resize(static_cast<std::size_t>(n));
      normal_[static_cast<std::size_t>(s)].resize(3 * static_cast<std::size_t>(n));
    }
    active_ = true;
    return true;
  }

  bool active() const { return active_; }
  const std::array<std::vector<int>, 2> &kept() const { return kept_; }
  int count(int side) const { return n_[static_cast<std::size_t>(side)]; }

  // One eye frame: sample both eyes from the current mjData. Fills rgb(side).
  void sample(const mjModel *m, mjData *d, const EyeScene &scene) {
    if (!active_)
      return;
    const auto t0 = std::chrono::steady_clock::now();
    const mjtByte groups[mjNGROUP] = {1, 1, 1, 0, 0, 0};  // visual geoms (0-2); colliders are 3
    int other_hits[2] = {0, 0};
    for (int s = 0; s < 2; ++s) {
      const std::size_t S = static_cast<std::size_t>(s);
      const mjtNum *R = d->cam_xmat + 9 * cam_[s], *P = d->cam_xpos + 3 * cam_[s];
      auto &wd = world_dir_[S];
      const int n = n_[S];
      for (int i = 0; i < n; ++i) {
        const double *c = &dir_cam_[S][3 * static_cast<std::size_t>(i)];
        for (int r = 0; r < 3; ++r)
          wd[3 * static_cast<std::size_t>(i) + r] = R[3 * r] * c[0] + R[3 * r + 1] * c[1] + R[3 * r + 2] * c[2];
      }
      mj_multiRay(m, d, P, wd.data(), groups, 1, head_, geomid_[S].data(), dist_[S].data(),
                  normal_[S].data(), n, mjMAXVAL);
      rays_ += n;
      for (int i = 0; i < n; ++i) {
        const std::size_t I = static_cast<std::size_t>(i);
        const double *v = &wd[3 * I];
        float acc[3] = {0, 0, 0};
        float trans = 1.0f;
        int g = geomid_[S][I];
        double dist = dist_[S][I];
        double n[3] = {normal_[S][3 * I], normal_[S][3 * I + 1], normal_[S][3 * I + 2]};
        double origin[3] = {P[0], P[1], P[2]};
        bool saw_other = false;
        for (int layer = 0; layer < 8 && trans > 0.02f; ++layer) {
          if (g < 0 || dist < 0.0) {
            float c[3];
            scene.sky(v, c);
            for (int k = 0; k < 3; ++k)
              acc[k] += trans * c[k];
            trans = 0.0f;
            break;
          }
          const int b = m->geom_bodyid[g];
          double hit[3];
          for (int k = 0; k < 3; ++k)
            hit[k] = origin[k] + dist * v[k];
          const bool through = see_through_[static_cast<std::size_t>(b)] != 0;
          if (!through) {
            if (other_body_[static_cast<std::size_t>(b)])
              saw_other = true;
            const double side = n[0] * v[0] + n[1] * v[1] + n[2] * v[2];
            if (side > 0.0)
              for (double &x : n)
                x = -x;
            float c[3];
            scene.shade(m, d, g, hit, n, c);
            const float a = std::clamp(scene.alpha(g), 0.0f, 1.0f);
            for (int k = 0; k < 3; ++k)
              acc[k] += trans * a * c[k];
            trans *= 1.0f - a;
            if (trans <= 0.02f)
              break;
          }
          // continue behind this surface
          const double eps = 1e-6;
          for (int k = 0; k < 3; ++k)
            origin[k] = hit[k] + eps * v[k];
          int gid = -1;
          mjtNum nn[3] = {0, 0, 0};
          dist = mj_ray(m, d, origin, v, groups, 1, through ? b : -1, &gid, nn);
          ++rays_;
          g = gid;
          for (int k = 0; k < 3; ++k)
            n[k] = nn[k];
        }
        if (trans > 0.02f) {  // layer cap: the rest is the sky
          float c[3];
          scene.sky(v, c);
          for (int k = 0; k < 3; ++k)
            acc[k] += trans * c[k];
        }
        for (int k = 0; k < 3; ++k)
          raw_[S][3 * I + static_cast<std::size_t>(k)] = acc[k];
        other_hits[s] += saw_other;
      }
      pool(s);
    }
    ++frames_;
    for (int s = 0; s < 2; ++s) {
      other_sum_[s] += other_hits[s];
      other_max_[s] = std::max(other_max_[s], other_hits[s]);
      if (other_hits[s] > 0)
        ++frames_seeing_other_[s];
      last_other_[s] = other_hits[s];
    }
    ms_ += std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count();
  }

  const float *rgb(int side) const { return out_[static_cast<std::size_t>(side)].data(); }
  const float *raw(int side) const { return raw_[static_cast<std::size_t>(side)].data(); }

  // diagnostics since the start
  long frames() const { return frames_; }
  long rays() const { return rays_; }
  double ms() const { return ms_; }
  int last_other(int side) const { return last_other_[side]; }
  double other_mean(int side) const { return frames_ ? static_cast<double>(other_sum_[side]) / frames_ : 0.0; }
  int other_max(int side) const { return other_max_[side]; }
  long frames_seeing_other(int side) const { return frames_seeing_other_[side]; }

 private:
  void pool(int s) {
    const std::size_t S = static_cast<std::size_t>(s);
    const auto &k = kept_[S];
    auto &o = out_[S];
    const int n = n_[S];
    if (k.size() == static_cast<std::size_t>(n)) {
      o = raw_[S];
      return;
    }
    std::fill(o.begin(), o.end(), 0.0f);
    std::vector<float> acc(3 * k.size(), 0.0f);
    std::vector<int> cnt(k.size(), 0);
    for (int i = 0; i < n; ++i) {
      const int j = owner_[S][static_cast<std::size_t>(i)];
      if (j < 0)
        continue;
      for (int c = 0; c < 3; ++c)
        acc[3 * static_cast<std::size_t>(j) + static_cast<std::size_t>(c)] += raw_[S][3 * static_cast<std::size_t>(i) + static_cast<std::size_t>(c)];
      ++cnt[static_cast<std::size_t>(j)];
    }
    for (std::size_t j = 0; j < k.size(); ++j)
      for (int c = 0; c < 3; ++c)
        o[3 * static_cast<std::size_t>(k[j]) + static_cast<std::size_t>(c)] =
            acc[3 * j + static_cast<std::size_t>(c)] / static_cast<float>(std::max(1, cnt[j]));
  }

  bool active_ = false;
  std::array<int, 2> n_{kOmmatidiumCount, kOmmatidiumCount};
  int head_ = -1;
  int cam_[2] = {-1, -1};
  std::array<std::vector<int>, 2> kept_, owner_;
  std::array<std::vector<double>, 2> dir_cam_, world_dir_;
  std::array<std::vector<int>, 2> geomid_;
  std::array<std::vector<mjtNum>, 2> dist_, normal_;
  std::array<std::vector<float>, 2> raw_, out_;
  std::vector<char> see_through_, other_body_;
  long frames_ = 0, rays_ = 0;
  double ms_ = 0.0;
  long other_sum_[2] = {0, 0}, frames_seeing_other_[2] = {0, 0};
  int other_max_[2] = {0, 0}, last_other_[2] = {0, 0};
};

}  // namespace nm_fly_eye
