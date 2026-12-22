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
// Bactrocera oleae (Rebora et al. 2020, Insects 11:189, doi:10.3390/insects11030189,
// section 3.3, text; methods 2.6): mated females 10-15 days old, wings waxed together, a
// human hair waxed to the thorax and tied to a FORT-10 load cell; the substrate, plain
// glass (the control each fly was tested on before and after the olive fruits), moved by
// a micromanipulator at 200 um/s along the surface (friction) or away from it (pull-off);
// the peak of the force-time curve over the fly's own weight ("safety factor"), n = 15:
// pull-off 39.7 +- 2.0 and friction 133.4 +- 9.7 at the start (35.9 +- 2.5 and 162.3 +-
// 20.2 at the end, not significantly different). So the shear-to-normal ratio is 3.36 and,
// shared evenly over six feet (an assumption: the whole fly was pulled, its feet were not
// measured one by one), one foot holds 6.6 body weights; a fly hanging on three feet still
// has about 20. Smaller flies need more acceleration to detach (Gorb et al. 2001, J Exp Biol
// 204:1421, doi:10.1242/jeb.204.8.1421) and weight-specific adhesion falls with size at
// isometric pad area (Labonte and Federle 2015, doi:10.1098/rstb.2014.0027), so this is the
// low side for a ~1 mg fly.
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
//   contact  the area is built only while the pad is pressed on the surface, with the
//            attachment time constant, and is lost over the same time constant once the pad
//            is off it (no step in the force: a jump of several body weights on a foot a
//            thousandth of the fly's mass shakes the whole stance).
//   release  LTM relaxation drops the active part; leg motion pulls the foot off, and
//            peels it: tilting the pad off the substrate (lifting the heel or the toe:
//            Niederegger and Gorb 2003) reduces its holding force to zero at kPeelDeg,
//            against the surface normal the pad was seated at, which follows a foot that
//            stays put (the pad re-seats); turning about the normal does not peel.
//   claws    on rough surfaces the claw tips interlock (Dai et al. 2002, doi:10.1242/
//            jeb.205.16.2479), only while the LTM flexes them; on smooth ones they do
//            nothing (Drosophila without working pulvilli walk on their claws and cannot
//            climb smooth walls: Huesken et al. 2015, doi:10.1242/jeb.108332). Their
//            holding force is taken equal to the pads' (an estimate). Claws hook only on
//            the surface the foot stands on, and engage and let go with the attachment
//            time constant.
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
  bool band_falloff = true;        // the pull falls to zero across the attachment band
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
    double claw = 0.0;                  // claw engagement, 0..1 (follows the LTM on a surface)
    double peel_held = 1.0;             // peel factor, smoothed with the attachment time
    bool seated = false;                // the pad has a seat (contact or claw hold left)
    std::array<double, 3> seat{};       // surface normal in the pretarsus frame at the seat
    // last step's readings
    bool touching = false;
    double flex = 0.0;    // LTM activation, 0..1
    double peel = 1.0;    // 1 = flat, 0 = peeled (instantaneous tilt)
    double force = 0.0;   // holding force F, model N (0 off the surface)
    double applied = 0.0; // the pull applied this step: F, less across the band, model N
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
    std::array<std::array<double, 3>, 6> out{};  // surface normal at the pad, out of the surface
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
            // the frame's normal points from geom[0] to geom[1]
            const double sgn = side == 0 ? -1.0 : 1.0;
            for (int k = 0; k < 3; ++k)
              out[i][static_cast<std::size_t>(k)] = sgn * con.frame[k];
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
    const double ramp = 1.0 - std::exp(-real_ms / cfg_.attach_ms);
    for (std::size_t i = 0; i < feet_.size(); ++i) {
      Foot &f = feet_[i];
      f.flex = 0.0;
      for (int o : f.ltm)
        f.flex += legs.activation(static_cast<std::size_t>(o));
      f.flex = f.pool > 0 ? std::clamp(f.flex / f.pool, 0.0, 1.0) : 0.0;
      const double before = f.applied;
      const double full = m->actuator_gainprm[mjNGAIN * f.act];
      f.touching = best[i] >= 0;
      if (!f.touching) {
        // off the surface: the pads' contact and the claws' hold go with the attachment
        // time constant (the adhesion acts on contacts only, so nothing pulls meanwhile)
        f.contact -= f.contact * ramp;
        f.claw -= f.claw * ramp;
        if (f.contact < 1e-3 && f.claw < 1e-3)
          f.seated = false;
        f.peel = 1.0;
        f.force = f.load = f.applied = 0.0;
      } else {
        const mjtNum *xm = d->xmat + 9 * f.body;  // pretarsus frame, row major
        const auto &n = out[i];
        if (!f.seated) {
          for (int k = 0; k < 3; ++k)
            f.seat[static_cast<std::size_t>(k)] = xm[k] * n[0] + xm[3 + k] * n[1] + xm[6 + k] * n[2];
          f.seated = true;
          f.peel_held = 1.0;
        }
        const double target = cfg_.passive_fraction + (1.0 - cfg_.passive_fraction) * f.flex;
        if (target < f.contact || pressed[i])
          f.contact += (target - f.contact) * ramp;
        f.claw += (f.flex - f.claw) * ramp;
        f.peel = peel(f, xm, n, real_ms);
        f.peel_held += (f.peel - f.peel_held) * ramp;
        const double u = f.contact * f.peel_held * grip[i].pad + f.claw * grip[i].claw;
        f.load = normal[i] - before;
        f.force = cfg_.adhesion ? u * full : 0.0;
        // MuJoCo's adhesion pulls with the whole F anywhere inside the pad's margin and with
        // nothing beyond it: a step of several body weights on a foot of 1/2000 of the fly's
        // mass whenever the pad crosses the band's edge. Here the pull falls smoothly from F
        // on the surface to zero at the band's edge, as a stretched liquid bridge would
        // (the holding force F, the peak, is unchanged).
        double band = 1.0;
        const double margin = m->geom_margin[f.geom];
        if (cfg_.band_falloff && margin > 0.0) {
          const double x = std::clamp(1.0 - d->contact[best[i]].dist / margin, 0.0, 1.0);
          band = x * x * (3.0 - 2.0 * x);
        }
        f.applied = f.force * band;
      }
      d->ctrl[f.act] = full > 0.0 ? f.applied / full : 0.0;
      // Shear: the load rubs with the Coulomb coefficient, the attachment force holds
      // shear_ratio times itself. MuJoCo has one coefficient per contact on the whole normal
      // force (load + F), so the pad's coefficient is their mean, weighted by force.
      const double load = std::max(0.0, f.load);
      const double mu = f.applied > 0.0
                            ? (cfg_.friction * load + cfg_.shear_ratio * f.applied) / (load + f.applied)
                            : cfg_.friction;
      m->geom_friction[3 * f.geom] = mu;
    }
  }

 private:
  // Holding factor of the pad after tilting off the substrate since it was seated: the angle
  // between the seat's surface normal (pretarsus frame `xm`, row major) and the surface
  // normal `n` now; the seat follows the foot with the re-seating time constant.
  double peel(Foot &f, const mjtNum *xm, const std::array<double, 3> &n, double real_ms) const {
    std::array<double, 3> was{}, now{};
    for (int k = 0; k < 3; ++k) {
      was[static_cast<std::size_t>(k)] = xm[3 * k] * f.seat[0] + xm[3 * k + 1] * f.seat[1] + xm[3 * k + 2] * f.seat[2];
      now[static_cast<std::size_t>(k)] = xm[k] * n[0] + xm[3 + k] * n[1] + xm[6 + k] * n[2];
    }
    const double c = was[0] * n[0] + was[1] * n[1] + was[2] * n[2];
    const double angle = std::acos(std::clamp(c, -1.0, 1.0));
    const double w = 1.0 - std::exp(-real_ms / cfg_.reseat_ms);
    double len = 0.0;
    for (std::size_t k = 0; k < 3; ++k) {
      f.seat[k] += w * (now[k] - f.seat[k]);
      len += f.seat[k] * f.seat[k];
    }
    len = std::sqrt(std::max(1e-12, len));
    for (double &s : f.seat)
      s /= len;
    return std::max(0.0, 1.0 - angle * 180.0 / 3.14159265358979323846 / cfg_.peel_deg);
  }

  FootConfig cfg_;
  bool active_ = false;
  std::array<Foot, 6> feet_;
};

}  // namespace nm_fly_feet
