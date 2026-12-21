// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// The fly's feet: attachment of the six pretarsi (two pulvilli and two claws each) to
// whatever they stand on, floor, wall or ceiling.
//
// Physics. Every foot is a contact sphere on its own body (<leg>_pretarsus) with a MuJoCo
// <adhesion> actuator (sim/mujoco/drosophila_melanogaster/*.xml, tools/drosophila-body
// mjcf_out.rs), as in flybody and NeuroMechFly: the attachment force F pulls the pad along
// the contact normal, the contact answers with the load plus F, and the foot comes off when
// the pull on it exceeds F. Unlike those two models, no gait or policy switches F: it
// follows from the contact and from the claw flexor's motor neurons (below).
//
// Magnitude. No pull-off force of an adult Drosophila was found. The reference is another
// brachyceran fly with the same feet (two setose pulvilli and two claws per leg),
// Bactrocera oleae: on glass the whole female resists 39.7 +- 2.0 body weights normal to
// the surface and 133.4 +- 9.7 along it (Rebora et al. 2020, Insects 11:189,
// doi:10.3390/insects11030189), so one of six feet carries 6.6 body weights and the
// shear-to-normal ratio is 3.36. Smaller flies need more acceleration to detach (Gorb et
// al. 2001, J Exp Biol 204:1421, doi:10.1242/jeb.204.8.1421) and weight-specific adhesion
// falls with size at isometric pad area (Labonte and Federle 2015, doi:10.1098/
// rstb.2014.0027), so this is the low side for a ~1 mg fly.
//
// Scale. The model is S = 8 times the fly in length at the real density, so its mass and
// weight are S^3 times the fly's, and every force in it (muscle force, aerodynamics) is
// Froude-scaled by S^3. Real adhesion follows pad area (S^2), so a fly really grown S times
// would hold S times worse for its weight. The model is the real fly in dynamic similarity,
// not a giant one: with F_model = S^3 F_real, F_model / (m_model g) = F_real / (m_real g).
// Hence F_foot = 6.6 m_model g, whatever S. The actuator's gain is that force, and its
// control is a pure number. Times are real-fly times times sqrt(S) (time_stretch).
//
// Control (no stick/unstick schedule, no command):
//   passive  a pad in contact keeps kPassiveFraction of its contact area with no muscle at
//            all. Pads deploy passively (when the leg is pulled towards the body: Federle et
//            al. 2002, doi:10.1093/icb/42.6.1100; Endlein and Federle 2013, doi:10.1098/
//            rspb.2012.2868; ants and stick insects), and a fly at rest hangs from a
//            ceiling. The value gives 1 body weight per foot, flybody's claw adhesion at
//            full control; it is an estimate.
//   active   the long tendon muscle (claw flexor) pulls the unguitractor, flexes the claws
//            and presses the pulvilli on the substrate (Niederegger and Gorb 2003,
//            doi:10.1016/s0022-1910(03)00048-9): contact area rises to the whole pad with
//            the activation of that leg's own LTM motor neurons.
//   contact  the area is built only while the pad is pressed on the surface, with a time
//            constant, and is lost at once when the pad leaves it.
//   release  LTM relaxation drops the active part; leg motion pulls the foot off, and
//            peels it: rotating the tarsus on the substrate (lifting, twisting: Niederegger
//            and Gorb 2003) reduces the pad's holding force to zero at kPeelDeg, against a
//            reference that follows a foot that stays put (the pad re-seats).
//   claws    on rough surfaces the claw tips interlock (Dai et al. 2002, doi:10.1242/
//            jeb.205.16.2479), only while the LTM flexes them; on smooth ones they do
//            nothing (Drosophila without working pulvilli walk on their claws and cannot
//            climb smooth walls: Huesken et al. 2015, doi:10.1242/jeb.108332). Their
//            holding force is taken equal to the pads' (an estimate).
// The surface decides how much of each works (`Grip`, model text "nmfoot:<body or geom>").

#include <mujoco/mujoco.h>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "fly_body.hpp"
#include "fly_muscles.hpp"

namespace nm_fly_feet {

using nm_webots::fly::FlyLegMuscles;
using nm_webots::fly::FlyMotorMap;
using nm_webots::fly::kLegPrefix;
using nm_webots::fly::time_stretch;

struct FootConfig {
  double passive_fraction = 0.15;  // of the pad's full contact, without the LTM (estimate)
  double attach_ms = 5.0;          // real ms, contact area growth under load (estimate)
  double peel_deg = 30.0;          // rotation on the substrate that peels the pad (estimate)
  double reseat_ms = 100.0;        // real ms, the pad re-seats at a held angle (estimate)
  double shear_ratio = 3.36;       // shear over normal holding force (Rebora et al. 2020)
  double friction = 1.0;           // Coulomb friction of the load itself (as without pads)
  bool adhesion = true;            // false: control condition, friction only
};

// How much of the pads' and the claws' holding force a surface allows (0..1). Smooth, clean
// surfaces: pads 1, claws 0. The values of the arena are estimates in the measured order:
// pads hold less on rough, waxy and wet surfaces, claws only where asperities exceed the
// claw tip.
struct Grip {
  float pad = 1.0f;
  float claw = 0.0f;
};

inline bool parse_grip(const std::string &data, Grip *g) {
  return std::sscanf(data.c_str(), " pad=%f claw=%f", &g->pad, &g->claw) == 2 && g->pad >= 0.0f &&
         g->pad <= 1.0f && g->claw >= 0.0f && g->claw <= 1.0f;
}

// Grip of every geom: "nmfoot:<name>" of the geom, else of its nearest tagged ancestor
// body, else the default.
class GripMap {
 public:
  void configure(const mjModel *m) {
    grip_.assign(static_cast<std::size_t>(m->ngeom), Grip{});
    std::vector<int> depth(static_cast<std::size_t>(m->ngeom), 1 << 30);
    for (int t = 0; t < m->ntext; ++t) {
      const char *name = m->names + m->name_textadr[t];
      if (std::strncmp(name, "nmfoot:", 7) != 0)
        continue;
      Grip g;
      const std::string data(m->text_data + m->text_adr[t], static_cast<std::size_t>(m->text_size[t]));
      const int geom = mj_name2id(m, mjOBJ_GEOM, name + 7);
      const int body = mj_name2id(m, mjOBJ_BODY, name + 7);
      if (!parse_grip(data, &g) || (geom < 0 && body < 0)) {
        std::fprintf(stderr, "[feet] ignored %s = %s\n", name, data.c_str());
        continue;
      }
      if (geom >= 0) {
        grip_[static_cast<std::size_t>(geom)] = g;
        depth[static_cast<std::size_t>(geom)] = -1;
        continue;
      }
      for (int i = 0; i < m->ngeom; ++i) {
        int up = 0, b = m->geom_bodyid[i];
        while (b > 0 && b != body) {
          b = m->body_parentid[b];
          ++up;
        }
        if (b == body && up < depth[static_cast<std::size_t>(i)]) {
          grip_[static_cast<std::size_t>(i)] = g;
          depth[static_cast<std::size_t>(i)] = up;
        }
      }
    }
  }
  const Grip &of(int geom) const { return grip_[static_cast<std::size_t>(geom)]; }

 private:
  std::vector<Grip> grip_;
};

class FlyFeet {
 public:
  struct Foot {
    int geom = -1, body = -1, act = -1;
    std::vector<int> ltm;  // network outputs of this leg's long tendon muscle
    int pool = 0;          // motor neurons sharing the muscle (at least ltm.size())
    // state
    double contact = 0.0;               // attached fraction of the pads, 0..1
    std::array<double, 4> seat{};       // pad orientation on the substrate it is seated at
    // last step's readings
    bool touching = false;
    double flex = 0.0;    // LTM activation, 0..1
    double peel = 1.0;    // 1 = flat, 0 = peeled
    double force = 0.0;   // holding force F, model N
    double load = 0.0;    // contact normal force less F: the load, model N (< 0: pulled)
  };

  // Finds the six feet of one fly; false when the model has none (feet without adhesion).
  bool configure(const mjModel *m, const std::string &prefix, const FlyMotorMap &map,
                 const FootConfig &cfg = {}) {
    cfg_ = cfg;
    active_ = true;
    for (int leg = 0; leg < 6; ++leg) {
      Foot &f = feet_[static_cast<std::size_t>(leg)];
      f = Foot{};
      const std::string p = prefix + kLegPrefix[leg];
      f.geom = mj_name2id(m, mjOBJ_GEOM, (p + "_pad").c_str());
      f.body = mj_name2id(m, mjOBJ_BODY, (p + "_pretarsus").c_str());
      f.act = mj_name2id(m, mjOBJ_ACTUATOR, (p + "_adhesion").c_str());
      if (f.geom < 0 || f.body < 0 || f.act < 0)
        active_ = false;
    }
    if (!active_)
      return false;
    for (std::size_t o = 0; o < map.outputs.size(); ++o) {
      const auto &spec = map.outputs[o];
      if (spec.effector != nm_webots::fly::Effector::leg_muscle ||
          spec.peripheral_target != "long_tendon_muscle")
        continue;
      const int leg = static_cast<int>(spec.leg);
      if (leg < 0 || leg >= 6)
        continue;
      Foot &f = feet_[static_cast<std::size_t>(leg)];
      f.ltm.push_back(static_cast<int>(o));
      f.pool = std::max(f.pool, spec.pool);
    }
    for (Foot &f : feet_)
      f.pool = std::max<int>(f.pool, static_cast<int>(f.ltm.size()));
    return true;
  }

  bool active() const { return active_; }
  const std::array<Foot, 6> &feet() const { return feet_; }
  std::array<Foot, 6> &feet() { return feet_; }
  FootConfig &config() { return cfg_; }

  // One physics step of dt_model_ms, from the contacts of the last mj_step: sets the
  // adhesion controls and the pads' friction for the next one.
  void step(mjModel *m, mjData *d, const GripMap &grips, const FlyLegMuscles &legs, double dt_model_ms) {
    if (!active_)
      return;
    std::array<double, 6> normal{};
    std::array<Grip, 6> grip{};
    std::array<int, 6> best{};
    best.fill(-1);
    std::array<bool, 6> pressed{};
    for (int c = 0; c < d->ncon; ++c) {
      const mjContact &con = d->contact[c];
      for (int side = 0; side < 2; ++side) {
        const int g = con.geom[side];
        if (g < 0)
          continue;
        for (std::size_t i = 0; i < feet_.size(); ++i) {
          if (feet_[i].geom != g)
            continue;
          if (best[i] < 0 || con.dist < d->contact[best[i]].dist) {
            best[i] = c;
            grip[i] = grips.of(con.geom[1 - side]);
          }
          if (con.efc_address >= 0) {
            mjtNum f[6];
            mj_contactForce(m, d, c, f);
            normal[i] += f[0];
            pressed[i] = pressed[i] || f[0] > 0.0;
          }
        }
      }
    }
    const double real_ms = dt_model_ms / time_stretch();
    for (std::size_t i = 0; i < feet_.size(); ++i) {
      Foot &f = feet_[i];
      f.flex = 0.0;
      for (int o : f.ltm)
        f.flex += legs.activation(static_cast<std::size_t>(o));
      f.flex = f.pool > 0 ? std::clamp(f.flex / f.pool, 0.0, 1.0) : 0.0;
      const double before = f.force;
      f.touching = best[i] >= 0;
      if (!f.touching) {
        f.contact = 0.0;
        f.peel = 1.0;
        f.force = f.load = 0.0;
      } else {
        const mjtNum *q = d->xquat + 4 * f.body;
        if (f.contact <= 0.0)
          std::copy(q, q + 4, f.seat.begin());
        const double target = cfg_.passive_fraction + (1.0 - cfg_.passive_fraction) * f.flex;
        if (target < f.contact || pressed[i])
          f.contact += (target - f.contact) * (1.0 - std::exp(-real_ms / cfg_.attach_ms));
        f.peel = peel(f, q, real_ms);
        const double full = m->actuator_gainprm[mjNGAIN * f.act];
        const double u = f.contact * f.peel * grip[i].pad + f.flex * grip[i].claw;
        f.load = normal[i] - before;
        f.force = cfg_.adhesion ? u * full : 0.0;
      }
      const double gain = m->actuator_gainprm[mjNGAIN * f.act];
      d->ctrl[f.act] = gain > 0.0 ? f.force / gain : 0.0;
      // Shear: the load rubs with the Coulomb coefficient, the attachment force holds
      // shear_ratio times itself. MuJoCo has one coefficient per contact on the whole normal
      // force (load + F), so the pad's coefficient is their mean, weighted by force.
      const double load = std::max(0.0, f.load);
      const double mu = f.force > 0.0 ? (cfg_.friction * load + cfg_.shear_ratio * f.force) / (load + f.force)
                                      : cfg_.friction;
      m->geom_friction[3 * f.geom] = mu;
    }
  }

 private:
  // Holding factor of the pad after rotating on the substrate since it was seated; the
  // seat follows the foot with the re-seating time constant.
  double peel(Foot &f, const mjtNum *q, double real_ms) const {
    double dot = 0.0;
    for (int k = 0; k < 4; ++k)
      dot += f.seat[static_cast<std::size_t>(k)] * q[k];
    const double angle = 2.0 * std::acos(std::clamp(std::fabs(dot), 0.0, 1.0));
    const double w = 1.0 - std::exp(-real_ms / cfg_.reseat_ms);
    double n = 0.0;
    for (int k = 0; k < 4; ++k) {
      double &s = f.seat[static_cast<std::size_t>(k)];
      s += w * ((dot < 0.0 ? -q[k] : q[k]) - s);
      n += s * s;
    }
    n = std::sqrt(std::max(1e-12, n));
    for (double &s : f.seat)
      s /= n;
    return std::max(0.0, 1.0 - angle * 180.0 / 3.14159265358979323846 / cfg_.peel_deg);
  }

  FootConfig cfg_;
  bool active_ = false;
  std::array<Foot, 6> feet_;
};

}  // namespace nm_fly_feet
