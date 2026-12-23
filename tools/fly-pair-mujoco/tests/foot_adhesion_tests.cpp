// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Physics tests of the flies' feet (fly_feet.hpp) in the fly-pair arena: no network runs
// here and nothing below is behaviour. Where a test needs muscle activity it gives the long
// tendon muscle's motor neurons a synthetic spike train and says so.
//
//   g++ -std=c++20 -O2 -I.. -I../vendor/se -I$MUJOCO/include foot_adhesion_tests.cpp
//       -L$MUJOCO/lib -lmujoco -Wl,-rpath,$MUJOCO/lib -o foot_adhesion_tests
//   ./foot_adhesion_tests ARENA.xml FEMALE_LABELS.json MALE_LABELS.json OUT_DIR TEST...
// TEST: hold | pull | step | floor | senses | walk | tension | fly_contact (each writes OUT_DIR/<test>.jsonl; hold also
// writes one physics_trace.jsonl per case for render_trace.py). Exits non-zero on a failed
// check.
//
// How a fly gets onto a wall: it is set down on the surface with gravity pressing it on, as
// on a floor; then gravity is turned to its true direction in 0.07 s of fly time. This is
// the test in which a surface with a standing fly is tilted.
//
// The abdomen: from round 12 (23 Dec 2026) it hangs on its ESTIMATED passive hinge, as in
// the closed loop (fly_pair_world.cpp, "Estimated: the abdomen hinge"). Superseded: every
// hold result up to round 10 had no hinge and the abdomen resting on the surface, bearing
// about 0.6 bw; rounds 10-11 held it with a test fixture (FOOT_TEST_ABDOMEN_FIXTURE=1, a
// joint equality at its rest angle) and are labelled "without the hinge". 'held' requires
// that no part of the fly but its legs bears more than kBodyBearingBw, and hold.jsonl
// reports the abdomen's own contact force.

#define FLY_PAIR_WORLD_LIBRARY
#include "../fly_pair_world.cpp"

#include <chrono>
#include <functional>
#include <map>
#include <sstream>
#include <sys/stat.h>

namespace {

int failures = 0;
void check(bool ok, const std::string &what) {
  std::printf("%s %s\n", ok ? "ok  " : "FAIL", what.c_str());
  failures += !ok;
}

using V = std::array<double, 3>;
V operator+(const V &a, const V &b) { return {a[0] + b[0], a[1] + b[1], a[2] + b[2]}; }
V operator*(const V &a, double k) { return {a[0] * k, a[1] * k, a[2] * k}; }
double dot(const V &a, const V &b) { return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]; }
V cross(const V &a, const V &b) {
  return {a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]};
}
double norm(const V &a) { return std::sqrt(dot(a, a)); }

struct Pose {
  std::string name;
  V at{}, normal{}, ahead{};  // surface point, normal out of the surface, body x axis
  double clear = 0.0;         // model m between the stand height and the set-down height
};

// The chamber wall is concave (6 mm radius, real): a fly set at its stand height over the
// tangent plane would have its outer feet about 0.19 mm inside the wall. It is set down
// this far out and pressed on by gravity instead (FOOT_TEST_WALL_CLEAR_MM, real mm).
double wall_clearance() {
  const char *e = std::getenv("FOOT_TEST_WALL_CLEAR_MM");
  return (e ? std::atof(e) : 0.25) * kBodyScale * 1e-3;
}

// The most the body (head, thorax, abdomen) may bear on a surface in a hold, body weights:
// none beyond the solver's numerical floor.
constexpr double kBodyBearingBw = 1e-4;

// Places on the arena's own surfaces (model m): the chamber stands at (-0.008, 0.002), its
// wall's inner faces are 0.048 out and its lid's underside 0.036 up.
constexpr double kLidUnderside = 0.036;
std::vector<Pose> poses() {
  const double a = 10.5 * 9.0 * M_PI / 180.0;  // the wall box behind the pair
  const V in{-std::cos(a), -std::sin(a), 0.0}, up{0, 0, 1};
  const V wall = V{-0.008, 0.002, 0.018} + in * -0.048;
  const double c = wall_clearance();
  return {{"floor", {-0.030, -0.008, 0.0}, up, {1, 0, 0}},
          {"wall_head_up", wall, in, up, c},
          {"wall_head_down", wall, in, up * -1.0, c},
          {"wall_sideways", wall, in, cross(up, in), c},
          {"lid_inverted", {-0.008, 0.002, kLidUnderside}, {0, 0, -1}, {1, 0, 0}}};
}

// The geoms a pose stands on: the table, the wall boxes or the lid.
bool on_pose_surface(const mjModel *m, int geom, const std::string &pose) {
  const char *n = mj_id2name(m, mjOBJ_GEOM, geom);
  const std::string name = n ? n : "";
  if (pose == "floor")
    return name == "table";
  if (pose == "lid_inverted")
    return name == "chamber_lid";
  return name.rfind("chamber_wall_", 0) == 0;
}

struct Bench {
  World w;
  int who = 0;  // the fly under test
  double stand = 0.0, weight = 0.0;
  std::vector<double> rest;  // qpos of the model as loaded
  double ltm_hz = 0.0;       // synthetic LTM drive (brain Hz; 100 = full excitation)
  double ltm_next_ms = 0.0;
  double ltm_tita_scale = 1.0;  // diagnostic only (FOOT_DIAG_LTM_TITA)
  // A test stimulus only: tone in the fly's own leg adductor MNs (the sternal adductor, ThC
  // adduction), spikes at flexor_hz (brain Hz) in every one of them, with the claw flexor
  // (LTM) drive beside it. Adduction draws each leg towards the body's midline, so a pad on
  // the surface is pulled towards the body; in a resting fly slow leg MNs fire tonically
  // (Azevedo et al. 2020). Nothing in the closed loop adds this; a brain-driven fly has to
  // find its own tone. FOOT_DIAG_TONE (diagnostics only): "adductor" (the default), "tibia"
  // (the tibia flexor and accessory tibia flexor MNs) or "both".
  double flexor_hz = 0.0;
  double flexor_next_ms = 0.0;
  std::vector<int> tone_mns() {
    const char *e = std::getenv("FOOT_DIAG_TONE");
    const std::string which = e ? e : "adductor";
    const bool add = which == "adductor" || which == "both", tib = which == "tibia" || which == "both";
    std::vector<int> out;
    const auto &outs = fly().map.outputs;
    for (std::size_t o = 0; o < outs.size(); ++o) {
      if (outs[o].effector != nm_webots::fly::Effector::leg_muscle)
        continue;
      const std::string &t = outs[o].peripheral_target;
      if ((add && t == "sternal_adductor_muscle") ||
          (tib && (t == "tibia_flexor_muscle" || t == "accessory_tibia_flexor_muscle")))
        out.push_back(static_cast<int>(o));
    }
    return out;
  }
  // Test fixture (like the welds and the abdomen fixture; never in the closed loop): a
  // posture drive in the fly's own leg MNs, so the hold tests have a body the legs carry.
  // Every leg-muscle MN of the fly under test but the claw flexor's (the case keeps its own
  // LTM drive) spikes at e x its full-excitation rate (MnRateDrive), with e in [0, 1] the
  // non-negative least-squares fit of the MNs' muscle torques at the current angles (moment
  // arms and peak forces of FlyLegMuscles; force-length and force-velocity left out) to a PD
  // torque towards the target pose on every actuated leg DOF: kp = the DOF's maximum torque
  // over kPostureSatRad, kd = kp x kPostureDampMs. Muscles only pull, so a DOF is moved by
  // its own antagonists. A case with tone keeps the tone's train in its adductor MNs, and the
  // drive takes the others (posture_setup after the case's rates are set). FOOT_TEST_POSTURE:
  //   "standing" (the hold tests' posture) derived: NeuroMechFly v2 neutral pose (the model's
  //              rest pose); front FTi measured: the femur-tibia angle set to 75 degrees, the
  //              most frequent one of flies resting on a ball (Dallmann et al. 2025 Nature,
  //              PMID 40963018, doi:10.1038/s41586-025-09554-2: tethered, front leg only,
  //              mode of 480 resting bouts of 11 flies). No wall or ceiling posture data
  //              exist for any fly, so the same joint angles serve on every surface.
  //   "neutral"  (diagnostics) the NeuroMechFly v2 neutral pose alone.
  static constexpr double kRestingFemurTibiaDeg = 75.0;  // Dallmann et al. 2025
  static constexpr double kPostureSatRad = 0.2;   // error at the full PD torque (test setting)
  static constexpr double kPostureDampMs = 5.0;   // model ms (test setting)
  static constexpr double kPostureUpdateMs = 1.0; // model ms between fits
  //   "clearance" (TEST-ONLY, task A of 23 Dec: test stand_height and, with
  //              FOOT_TEST_CAP_POSTURE=clearance, the capability rig; never in the closed loop,
  //              a model, a shipped value or a video) the "standing" pose with only the joints
  //              that set the body's height changed: every leg's CTr pitch (femur depression,
  //              the trochanter depressor's direction) by one common angle and, only if that
  //              cannot reach the height inside the joint ranges, every leg's FTi (tibia
  //              extension) by a second one, so that the thorax (the root body's origin, the
  //              NeuroMechFly thorax frame) stands FOOT_TEST_CLEARANCE_MM (real mm; 1.0 by
  //              default, the coordinator's reading of Pratt et al. 2024 Curr Biol, PMID
  //              39216486, whose text gives no standing height and no reference point) above
  //              the least-squares plane of the six pads' lowest points, the body upright. Each
  //              leg's sign is the one that lowers its pad (measured on the model, not assumed);
  //              a changed joint stays kClearanceRangeMargin inside its range, so that no joint
  //              limit carries the body. Designed once per fly (design_clearance), set down
  //              in that pose.
  struct Clearance {
    bool done = false, reached = false;
    double ctr = 0.0, fti = 0.0;  // the common changes (rad), signed per leg below
    std::array<double, 6> ctr_sign{}, fti_sign{};
    double stand = 0.0;  // root origin above the lowest pad point, upright (model m)
    std::string report;  // JSON object
  };
  std::array<Clearance, 2> clearance{};
  static constexpr double kClearanceRangeMargin = 0.05;  // rad (test setting)
  static constexpr double kClearanceSetDownMm = 0.005;   // real mm above the floor at set-down
  static double clearance_target_mm() {
    const char *e = std::getenv("FOOT_TEST_CLEARANCE_MM");
    return e ? std::atof(e) : 1.0;
  }
  static bool is_dof(int i, const char *suffix) {
    const std::string n = kDofs[i].motor, s = suffix;
    return n.size() > s.size() && n.compare(n.size() - s.size(), s.size(), s) == 0;
  }
  int dof_joint(int i) {
    for (int j = 0; j < w.m->njnt; ++j)
      if (w.m->jnt_qposadr[j] == fly().qadr[static_cast<std::size_t>(i)])
        return j;
    return -1;
  }
  // a DOF's target with a change, held kClearanceRangeMargin inside the joint's range
  double clearance_q(int i, double base, double delta) {
    const int j = dof_joint(i);
    double q = base + delta;
    if (j >= 0 && w.m->jnt_limited[j])
      q = std::clamp(q, w.m->jnt_range[2 * j] + kClearanceRangeMargin, w.m->jnt_range[2 * j + 1] - kClearanceRangeMargin);
    return q;
  }
  bool clearance_clamped(int i, double base, double delta) {
    return std::fabs(clearance_q(i, base, delta) - (base + delta)) > 1e-12;
  }
  std::string posture;  // empty: off
  std::vector<int> posture_dofs, posture_mns;
  std::vector<double> posture_target, posture_e, posture_last_ms;
  double posture_next_update_ms = 0.0;
  long posture_spikes = 0;
  std::vector<double> posture_G;  // the last fit's torques per unit excitation (DOF x MN)
  void posture_setup() {
    posture_spikes = 0;
    posture_dofs.clear();
    posture_mns.clear();
    if (posture.empty())
      return;
    Fly &f = fly();
    for (int i = 0; i < kDofCount; ++i) {
      const std::string n = kDofs[i].motor;
      const bool leg = n.size() > 3 && n[2] == '_' && (n[0] == 'l' || n[0] == 'r') &&
                       (n[1] == 'f' || n[1] == 'm' || n[1] == 'h');
      if (leg && f.act[i] >= 0 && !kDofs[i].kinematic)
        posture_dofs.push_back(i);
    }
    std::vector<char> ltm(f.map.outputs.size(), 0);
    for (const auto &foot : f.feet.feet())
      for (int o : foot.ltm)
        ltm[static_cast<std::size_t>(o)] = 1;
    if (flexor_hz > 0.0)  // the tone's MNs keep its own train
      for (int o : tone_mns())
        ltm[static_cast<std::size_t>(o)] = 1;
    for (std::size_t o = 0; o < f.map.outputs.size(); ++o)
      if (f.map.outputs[o].effector == nm_webots::fly::Effector::leg_muscle && !ltm[o] &&
          f.map.outputs[o].inert.empty())
        posture_mns.push_back(static_cast<int>(o));
    posture_target.assign(kDofCount, 0.0);
    for (int i : posture_dofs) {  // the rest qpos (NeuroMechFly v2 neutral pose)
      posture_target[static_cast<std::size_t>(i)] = rest[static_cast<std::size_t>(f.qadr[i])];
      // the model's FTi angle is flexion from a straight leg (anatomical = qpos + joint_zero):
      // femur-tibia 75 degrees is FTi 105 (measured on the model: 75.4 degrees between the
      // femur, CTr to FTi, and the tibia, FTi to TiTa)
      const std::string n = kDofs[i].motor;
      if ((posture == "standing" || posture == "clearance") && (n == "lf_fti" || n == "rf_fti"))
        posture_target[static_cast<std::size_t>(i)] =
            M_PI - kRestingFemurTibiaDeg * M_PI / 180.0 - nm_webots::fly::joint_zero(i);
      // FOOT_DIAG_PRETENSION_DEG (TEST-ONLY diagnostic, never in the closed loop): every
      // leg's FTi target this much more flexed (FTi + is flexion), so that a leg whose pad is
      // anchored keeps pulling it towards the body, the pre-tension of a hanging insect
      // (Labonte and Federle 2016, PMID 27605165); the drive's error saturates at
      // kPostureSatRad, so 20 degrees asks for the DOF's full torque
      if (const char *e = std::getenv("FOOT_DIAG_PRETENSION_DEG");
          e && n.size() > 4 && n.compare(n.size() - 4, 4, "_fti") == 0)
        posture_target[static_cast<std::size_t>(i)] += std::atof(e) * M_PI / 180.0;
    }
    if (posture == "clearance") {  // the standing pose with the body-height joints changed
      const Clearance &c = clearance[static_cast<std::size_t>(who)];
      if (!c.done)
        std::printf("warning: clearance pose not designed for fly %d: the standing pose\n", who);
      for (int i : posture_dofs) {
        const int l = dof_leg(i);
        auto &t = posture_target[static_cast<std::size_t>(i)];
        if (l >= 0 && is_dof(i, "_ctr_pitch"))
          t = clearance_q(i, t, c.ctr_sign[static_cast<std::size_t>(l)] * c.ctr);
        else if (l >= 0 && is_dof(i, "_fti"))
          t = clearance_q(i, t, c.fti_sign[static_cast<std::size_t>(l)] * c.fti);
      }
    }
    posture_e.assign(posture_mns.size(), 0.0);
    posture_last_ms.assign(posture_mns.size(), -1e9);
    posture_next_update_ms = 0.0;
  }
  // TEST-ONLY capability rig (test "capability"; never in the closed loop, a model, a shipped
  // value or a video): with cap_pose set, the posture drive's fit asks every leg whose pad is on
  // the pose's surface for the joint torques that make that pad's net surface force (contact
  // plus attachment) a target ground reaction force, tau = bias - passive - J^T F (J the pad's
  // translational Jacobian on the leg's own DOFs) less the drive's damping; the other legs keep
  // the standing posture. It still acts only through MN spike rates (the same NNLS fit, the
  // same MnRateDrive trains). Targets (cap_targets), weight W, up u (against gravity), n the
  // surface normal towards the fly, s along the surface (u's part in it):
  //   wall (|u in the surface| > 0.5): the legs above the centre of mass pull and those below
  //     push, as in Weaver ants climbing a vertical glass plate (Endlein and Federle 2015, PLoS
  //     One 10:e0141269, PMID 26559941, doi:10.1371/journal.pone.0141269: vertical force
  //     medians 0.67 bw above the CoM, 0.12 bw below; normal force -0.29 bw (adhesive) above,
  //     +0.12 bw (compressive) below). The weight along the surface is shared in the ratio
  //     0.67 : 0.12; the normal forces keep those signs and are scaled (alpha above, beta
  //     below) so that the fly is in static equilibrium: the normal forces sum to W (u.n) and
  //     balance the pitching moment of the weight at the CoM's height over the surface.
  //   lid (u.n < -0.866): every pad on the lid pulls W |u.n| / n_pads off it, with a shear
  //     away from its coxa (the leg pulling the pad inwards) of cap_shear_margin x the least
  //     the pad law needs to hold that pull, (pull - c x shear_free_bw W) / shear_slope.
  //   floor (u.n > 0.866): every pad presses W (u.n) / n_pads, no shear.
  std::string cap_pose;  // empty: off
  V cap_at{}, cap_normal{0, 0, 1};
  double cap_shear_margin = 1.5;  // test setting
  std::array<V, 6> cap_grf{};
  std::array<char, 6> cap_stance{};
  std::array<char, 6> cap_above{};
  std::vector<double> posture_tau, posture_res;
  // What the target ground reaction forces do with the fit's torque on the stance legs:
  // replace the PD torque (the capability rig), add to it (stand_height "pd_load": the PD
  // torque towards the pose plus the static load), or only be recorded (stand_height "pd").
  enum class CapUse { replace, add, report };
  CapUse cap_use = CapUse::replace;
  std::vector<double> posture_need;  // per driven DOF: the static torque for the target forces
  // with want_muscles: per driven DOF, each muscle's torque at full excitation in the last fit
  // (model N m; "direct:<MN>" for an MN acting on the joint directly)
  bool want_muscles = false;
  std::vector<std::map<std::string, double>> muscle_G;
  std::string cap_mode;
  int dof_leg(int i) const {
    const std::string n = kDofs[i].motor;
    for (int l = 0; l < 6; ++l)
      if (n.rfind(std::string(nm_webots::fly::kLegPrefix[l]) + "_", 0) == 0)
        return l;
    return -1;
  }
  void cap_targets() {
    Fly &f = fly();
    const V g{w.m->opt.gravity[0], w.m->opt.gravity[1], w.m->opt.gravity[2]};
    const V up = g * (-1.0 / std::max(1e-12, norm(g)));
    const V &n = cap_normal;
    const auto on = pads_on_surface(cap_pose);
    const int rootb = w.m->body_rootid[f.root];
    const V com = point(w.d->subtree_com + 3 * rootb);
    const double un = dot(up, n);
    V ut = up + n * -un;
    const double utn = norm(ut);
    int np = 0;
    for (int l = 0; l < 6; ++l) {
      cap_stance[static_cast<std::size_t>(l)] = on[static_cast<std::size_t>(l)];
      cap_above[static_cast<std::size_t>(l)] = 0;
      cap_grf[static_cast<std::size_t>(l)] = {0, 0, 0};
      np += on[static_cast<std::size_t>(l)];
    }
    if (np == 0)
      return;
    const double W = weight;
    if (utn > 0.5) {
      cap_mode = "wall";
      ut = ut * (1.0 / utn);
      const double h = dot(com + cap_at * -1.0, n);
      std::array<double, 6> d{}, s{};
      double ssum = 0.0;
      for (int l = 0; l < 6; ++l) {
        const auto k = static_cast<std::size_t>(l);
        if (!on[k])
          continue;
        d[k] = dot(pad_at(l) + com * -1.0, ut);
        cap_above[k] = d[k] > 0.0;
        s[k] = cap_above[k] ? 0.67 : 0.12;
        ssum += s[k];
      }
      double Sa = 0.0, Sb = 0.0, A = 0.0, B = 0.0;
      for (int l = 0; l < 6; ++l) {
        const auto k = static_cast<std::size_t>(l);
        if (!on[k])
          continue;
        s[k] *= W * utn / ssum;
        (cap_above[k] ? Sa : Sb) += s[k];
        (cap_above[k] ? A : B) += std::fabs(d[k]) * s[k];
      }
      // -alpha Sa + beta Sb = W (u.n);  alpha A + beta B = h W |u_s|
      double alpha = 0.0, beta = 0.0;
      const double fn = W * un, mo = h * W * utn, det = -Sa * B - Sb * A;
      if (Sa > 0.0 && Sb > 0.0 && std::fabs(det) > 1e-30) {
        alpha = (fn * B - Sb * mo) / det;
        beta = (-Sa * mo - A * fn) / det;
      }
      if (!(alpha >= 0.0 && beta >= 0.0)) {  // one side only: the moment decides
        alpha = Sa > 0.0 && A > 0.0 ? std::max(0.0, mo / A) : 0.0;
        beta = alpha == 0.0 && B > 0.0 ? std::max(0.0, mo / B) : 0.0;
      }
      for (int l = 0; l < 6; ++l) {
        const auto k = static_cast<std::size_t>(l);
        if (on[k])
          cap_grf[k] = ut * s[k] + n * (cap_above[k] ? -alpha * s[k] : beta * s[k]);
      }
      return;
    }
    const auto &fc = f.feet.config();
    if (un < -0.866) {
      cap_mode = "lid";
      const double pull = W * -un / np;
      for (int l = 0; l < 6; ++l) {
        const auto k = static_cast<std::size_t>(l);
        if (!on[k])
          continue;
        cap_above[k] = 1;
        const auto &ft = f.feet.feet()[k];
        const double smin = std::max(0.0, (pull - ft.contact * fc.shear_free_bw * W) / fc.shear_slope);
        V out = pad_at(l) + point(w.d->xpos + 3 * ft.coxa) * -1.0;
        out = out + n * -dot(out, n);
        const double on_ = norm(out);
        cap_grf[k] = n * -pull + (on_ > 1e-12 ? out * (cap_shear_margin * smin / on_) : V{0, 0, 0});
      }
      return;
    }
    cap_mode = "floor";
    for (int l = 0; l < 6; ++l)
      if (on[static_cast<std::size_t>(l)])
        cap_grf[static_cast<std::size_t>(l)] = n * (W * un / np);
  }
  void cap_torques(std::vector<double> &tau) {
    cap_targets();
    posture_need.assign(posture_dofs.size(), 0.0);
    Fly &f = fly();
    const auto &body = nm_webots::fly::motor_body(f.male);
    const int nv = w.m->nv;
    std::vector<mjtNum> jac(3 * static_cast<std::size_t>(nv));
    for (int l = 0; l < 6; ++l) {
      const auto k = static_cast<std::size_t>(l);
      if (!cap_stance[k])
        continue;
      const auto &ft = f.feet.feet()[k];
      const V pad = pad_at(l);
      mj_jac(w.m, w.d, jac.data(), nullptr, pad.data(), ft.body);
      for (std::size_t r = 0; r < posture_dofs.size(); ++r) {
        const int i = posture_dofs[r];
        if (dof_leg(i) != l)
          continue;
        const int da = f.dadr[static_cast<std::size_t>(i)];
        double jf = 0.0;
        for (int a = 0; a < 3; ++a)
          jf += jac[static_cast<std::size_t>(a * nv + da)] * cap_grf[k][static_cast<std::size_t>(a)];
        const double kp = body.dofs[i].max_torque_model / kPostureSatRad;
        const double need = w.d->qfrc_bias[da] - w.d->qfrc_passive[da] - jf;
        posture_need[r] = need;
        if (cap_use == CapUse::replace)
          tau[r] = need - kp * kPostureDampMs * 1e-3 * w.d->qvel[da];
        else if (cap_use == CapUse::add)
          tau[r] += need;
      }
    }
  }
  void posture_fit() {
    Fly &f = fly();
    const std::size_t nd = posture_dofs.size(), nm = posture_mns.size();
    std::vector<int> row(kDofCount, -1), col(f.map.outputs.size(), -1);
    for (std::size_t r = 0; r < nd; ++r)
      row[static_cast<std::size_t>(posture_dofs[r])] = static_cast<int>(r);
    for (std::size_t c = 0; c < nm; ++c)
      col[static_cast<std::size_t>(posture_mns[c])] = static_cast<int>(c);
    std::vector<double> G(nd * nm, 0.0), tau(nd, 0.0);
    const auto &body = nm_webots::fly::motor_body(f.male);
    for (std::size_t r = 0; r < nd; ++r) {
      const int i = posture_dofs[r];
      const double kp = body.dofs[i].max_torque_model / kPostureSatRad;
      const double q = w.d->qpos[f.qadr[i]], qd = w.d->qvel[f.dadr[i]];
      tau[r] = kp * (posture_target[static_cast<std::size_t>(i)] - q) - kp * kPostureDampMs * 1e-3 * qd;
    }
    if (!cap_pose.empty())
      cap_torques(tau);
    if (want_muscles)
      muscle_G.assign(nd, {});
    for (std::size_t u = 0; u < f.legs.units(); ++u) {
      const auto &unit = f.legs.unit(u);
      const int c = col[static_cast<std::size_t>(unit.output)];
      if (c < 0)
        continue;
      const auto &g = f.legs.geometry(u);
      for (int d = 0; d < unit.dof_count; ++d) {
        const int i = unit.dof[d], r = row[static_cast<std::size_t>(i)];
        if (r < 0)
          continue;
        const double qa = w.d->qpos[f.qadr[i]] + nm_webots::fly::joint_zero(i);
        const double lever = f.legs.lever_mm(u, d, qa);
        const double gx = cf_gain(i, unit.share * g.peak_force_uN * body.muscle_force_ratio * lever *
                                         body.muscle_length_ratio * 1e-9 * nm_webots::fly::torque_scale());
        G[static_cast<std::size_t>(r) * nm + static_cast<std::size_t>(c)] += gx;
        if (want_muscles)
          muscle_G[static_cast<std::size_t>(r)][g.name] += gx;
      }
    }
    for (const auto &dm : f.legs.direct()) {
      const int c = col[static_cast<std::size_t>(dm.output)], r = row[static_cast<std::size_t>(dm.dof)];
      if (c >= 0 && r >= 0) {
        G[static_cast<std::size_t>(r) * nm + static_cast<std::size_t>(c)] += cf_gain(dm.dof, dm.per_unit);
        if (want_muscles)
          muscle_G[static_cast<std::size_t>(r)]["direct:" + f.out_labels[static_cast<std::size_t>(dm.output)]] +=
              cf_gain(dm.dof, dm.per_unit);
      }
    }
    posture_G = G;
    // box-constrained least squares by projected gradient, warm-started
    double L = 0.0;
    for (double x : G)
      L += x * x;
    if (L <= 0.0)
      return;
    std::vector<double> res(nd), grad(nm);
    for (int it = 0; it < 60; ++it) {
      for (std::size_t r = 0; r < nd; ++r) {
        double a = -tau[r];
        for (std::size_t c = 0; c < nm; ++c)
          a += G[r * nm + c] * posture_e[c];
        res[r] = a;
      }
      for (std::size_t c = 0; c < nm; ++c) {
        double a = 0.0;
        for (std::size_t r = 0; r < nd; ++r)
          a += G[r * nm + c] * res[r];
        posture_e[c] = std::clamp(posture_e[c] - a / L, 0.0, 1.0);
      }
    }
    if (!cap_pose.empty()) {  // the capability rig's record: the torque asked and what the fit missed
      posture_tau = tau;
      posture_res.assign(nd, 0.0);
      for (std::size_t r = 0; r < nd; ++r) {
        double a = -tau[r];
        for (std::size_t c = 0; c < nm; ++c)
          a += G[r * nm + c] * posture_e[c];
        posture_res[r] = a;
      }
    }
  }
  void posture_step() {
    if (posture.empty())
      return;
    if (w.now_ms >= posture_next_update_ms) {
      posture_fit();
      posture_next_update_ms = w.now_ms + kPostureUpdateMs;
    }
    for (std::size_t c = 0; c < posture_mns.size(); ++c) {
      // the interval at the current rate, from the last spike (a rate that rises is followed at
      // once, not after the long interval of a low one)
      const double hz = posture_e[c] * fly().rate_drive.full_rate_hz(static_cast<std::size_t>(posture_mns[c]));
      if (hz < 1e-3 || w.now_ms - posture_last_ms[c] < 1000.0 / hz)
        continue;
      fly().rate_drive.spike(static_cast<std::size_t>(posture_mns[c]), w.now_ms);
      // the MNs of a pool fire asynchronously: a train that starts (again) takes its own
      // phase (golden-ratio spread over the MNs), so the twitches of a pool do not add up in
      // step (a test setting)
      const bool start = w.now_ms - posture_last_ms[c] > 2.0 * 1000.0 / hz;
      const double phase = std::fmod(0.6180339887 * static_cast<double>(c), 1.0);
      posture_last_ms[c] = start ? w.now_ms - phase * 1000.0 / hz : w.now_ms;
      ++posture_spikes;
    }
  }
  // Diagnostics: per driven DOF the error (deg), the PD torque asked and the muscles' torque
  // (both over the DOF's maximum torque), and how many of the MNs are at full excitation.
  void posture_dump(const char *tag) {
    if (posture.empty())
      return;
    Fly &f = fly();
    const auto &body = nm_webots::fly::motor_body(f.male);
    int full = 0;
    double mean = 0.0;
    for (double e : posture_e) {
      full += e > 0.99;
      mean += e;
    }
    std::printf("     posture %s: %zu MNs, mean e %.3f, %d at full, %ld spikes; leg torque clamps %zu steps\n", tag,
                posture_mns.size(), posture_mns.empty() ? 0.0 : mean / posture_mns.size(), full, posture_spikes,
                f.legs.clamped_steps());
    std::string line;
    for (const int &i : posture_dofs) {
      const double mx = body.dofs[i].max_torque_model;
      const double q = w.d->qpos[f.qadr[i]], qd = w.d->qvel[f.dadr[i]];
      const double kp = mx / kPostureSatRad;
      const double ask = kp * (posture_target[static_cast<std::size_t>(i)] - q) - kp * kPostureDampMs * 1e-3 * qd;
      // the drive's capacity on the DOF: every MN pulling one way at full excitation
      double cp = 0.0, cn = 0.0;
      const std::size_t r = static_cast<std::size_t>(&i - posture_dofs.data()), nm = posture_mns.size();
      if (posture_G.size() == posture_dofs.size() * nm)
        for (std::size_t c = 0; c < nm; ++c) {
          const double gx = posture_G[r * nm + c];
          (gx > 0.0 ? cp : cn) += gx;
        }
      char b[160];
      std::snprintf(b, sizeof b, " %s %+.1f deg (ask %+.2f got %+.2f cap %+.2f/%+.2f)", kDofs[i].motor,
                    (posture_target[static_cast<std::size_t>(i)] - q) * 180.0 / M_PI, ask / mx,
                    f.torque[static_cast<std::size_t>(i)] / mx, cp / mx, cn / mx);
      line += b;
      if (line.size() > 300) {
        std::printf("      %s\n", line.c_str());
        line.clear();
      }
    }
    if (!line.empty())
      std::printf("      %s\n", line.c_str());
    // one DOF in detail (FOOT_DIAG_POSTURE_DOF, e.g. lh_ctr_pitch): every muscle unit on it
    const char *one = std::getenv("FOOT_DIAG_POSTURE_DOF");
    if (!one)
      return;
    const int i = nm_webots::fly::dof_index(one);
    if (i < 0)
      return;
    std::vector<int> col(f.map.outputs.size(), -1);
    for (std::size_t c = 0; c < posture_mns.size(); ++c)
      col[static_cast<std::size_t>(posture_mns[c])] = static_cast<int>(c);
    double sum = 0.0;
    for (std::size_t u = 0; u < f.legs.units(); ++u) {
      const auto &unit = f.legs.unit(u);
      for (int d = 0; d < unit.dof_count; ++d) {
        if (unit.dof[d] != i)
          continue;
        const auto &g = f.legs.geometry(u);
        const double qa = w.d->qpos[f.qadr[i]] + nm_webots::fly::joint_zero(i);
        const double arm = f.legs.lever_mm(u, d, qa);
        const double tq = unit.reading.force_uN * arm * body.muscle_length_ratio * 1e-9 *
                          nm_webots::fly::torque_scale();
        sum += tq;
        const int c = col[static_cast<std::size_t>(unit.output)];
        std::printf("       %s unit %s out %d (%s): e %.2f exc %.2f act %.2f L~ %.3f [%.2f %.2f] V~ %+.3f F %.2f of %.2f uN arm %+.4f mm "
                    "torque %+.3f of max\n",
                    one, g.name, unit.output, f.map.outputs[static_cast<std::size_t>(unit.output)].peripheral_target.c_str(),
                    c >= 0 ? posture_e[static_cast<std::size_t>(c)] : -1.0,
                    static_cast<std::size_t>(unit.output) < f.exc.size() ? f.exc[static_cast<std::size_t>(unit.output)] : -1.0,
                    f.legs.activation(static_cast<std::size_t>(unit.output)), unit.reading.length_norm, g.lmin, g.lmax,
                    unit.reading.velocity_norm, unit.reading.force_uN, unit.share * g.peak_force_uN * body.muscle_force_ratio,
                    arm, tq / body.dofs[i].max_torque_model);
      }
    }
    std::printf("       %s: muscle torque %+.3f of max (%.3e N m model), max %.3e\n", one,
                sum / body.dofs[i].max_torque_model, sum, body.dofs[i].max_torque_model);
  }
  // TEST-ONLY counterfactual, diagnostics only (FOOT_DIAG_CF; never in the closed loop, never
  // in a model or a shipped value): the leg muscles' torque in chosen directions of chosen leg
  // DOFs multiplied, to ask whether the wall and lid holds fail for want of muscle capacity.
  // The gain is per DOF and per direction, applied to every muscle unit's (and tarsal MN's)
  // torque on that DOF in that direction, in the drive's fit and in the torque applied; the
  // DOF's torque clamp stays. Gains come from the capacities at the rest pose (every non-inert
  // MN fully excited, force-length and force-velocity at 1, as in "capacity"):
  //   "sym"      every leg DOF's weaker direction raised to its stronger direction's capacity
  //   "flexpro"  only FTi flexion (+) and ThC pitch - (promotion) raised to their antagonists'
  //   "az"       as "flexpro", but FTi flexion raised to the DOF's clamp: Azevedo et al. 2020
  //              (eLife, PMID 32490810, doi:10.7554/eLife.56754) measured about 85-100 uN at
  //              the tibia tip of the front leg, about 35-42 uN mm at the FTi joint, more than
  //              the clamp (20 / 12 uN mm real, female / male), so the clamp binds
  // A direction with no MN at all stays at zero (reported).
  std::string cf;
  std::vector<double> cf_pos, cf_neg;  // per kDofs index
  double cf_gain(int dof, double torque) const {
    if (cf.empty() || cf_pos.empty())
      return torque;
    return torque * (torque > 0.0 ? cf_pos[static_cast<std::size_t>(dof)] : cf_neg[static_cast<std::size_t>(dof)]);
  }
  void cf_setup() {
    cf_pos.assign(kDofCount, 1.0);
    cf_neg.assign(kDofCount, 1.0);
    if (cf.empty())
      return;
    Fly &f = fly();
    const auto &body = nm_webots::fly::motor_body(f.male);
    std::vector<double> pos(kDofCount, 0.0), neg(kDofCount, 0.0);
    for (std::size_t u = 0; u < f.legs.units(); ++u) {
      const auto &unit = f.legs.unit(u);
      if (!f.map.outputs[static_cast<std::size_t>(unit.output)].inert.empty())
        continue;
      const auto &g = f.legs.geometry(u);
      for (int d = 0; d < unit.dof_count; ++d) {
        const int i = unit.dof[d];
        const double qa = w.d->qpos[f.qadr[i]] + nm_webots::fly::joint_zero(i);
        const double arm = f.legs.lever_mm(u, d, qa);
        const double tq = unit.share * g.peak_force_uN * body.muscle_force_ratio * arm *
                          body.muscle_length_ratio * 1e-9 * nm_webots::fly::torque_scale();
        (tq > 0.0 ? pos : neg)[static_cast<std::size_t>(i)] += std::fabs(tq);
      }
    }
    for (const auto &dm : f.legs.direct())
      if (f.map.outputs[static_cast<std::size_t>(dm.output)].inert.empty())
        (dm.per_unit > 0.0 ? pos : neg)[static_cast<std::size_t>(dm.dof)] += std::fabs(dm.per_unit);
    std::string zero;
    for (int i : posture_dofs) {
      const auto k = static_cast<std::size_t>(i);
      const std::string n = kDofs[i].motor;
      const bool fti = n.size() > 4 && n.compare(n.size() - 4, 4, "_fti") == 0;
      const bool pitch = n.size() > 10 && n.compare(n.size() - 10, 10, "_thc_pitch") == 0;
      const double mx = body.dofs[i].max_torque_model;
      if (cf == "sym") {
        if (pos[k] < neg[k] && pos[k] > 0.0)
          cf_pos[k] = neg[k] / pos[k];
        else if (pos[k] < neg[k])
          zero += " " + n + "+";
        else if (neg[k] < pos[k] && neg[k] > 0.0)
          cf_neg[k] = pos[k] / neg[k];
        else if (neg[k] < pos[k])
          zero += " " + n + "-";
      } else {
        if (fti && pos[k] > 0.0)
          cf_pos[k] = std::max(1.0, (cf == "az" ? mx : neg[k]) / pos[k]);
        if (pitch && neg[k] > 0.0)
          cf_neg[k] = std::max(1.0, pos[k] / neg[k]);
        if ((fti && pos[k] <= 0.0) || (pitch && neg[k] <= 0.0))
          zero += " " + n + (fti ? "+" : "-");
      }
    }
    std::string line;
    for (int i : posture_dofs) {
      const auto k = static_cast<std::size_t>(i);
      if (cf_pos[k] != 1.0 || cf_neg[k] != 1.0) {
        char t[96];
        std::snprintf(t, sizeof t, " %s x%.3g/x%.3g", kDofs[i].motor, cf_pos[k], cf_neg[k]);
        line += t;
      }
    }
    std::printf("     TEST-ONLY counterfactual %s (%s): gains +/-:%s%s%s\n", cf.c_str(), f.male ? "male" : "female",
                line.c_str(),
                zero.empty() ? "" : "; no MN at all, left at 0:", zero.c_str());
  }
  // After pre_step: the fly's leg torques again, with the gains, clamped, into its controls.
  long cf_checks = 0;
  void cf_apply() {
    if (cf.empty())
      return;
    Fly &f = fly();
    const auto &body = nm_webots::fly::motor_body(f.male);
    std::vector<double> raw(kDofCount, 0.0), tq(kDofCount, 0.0);
    std::vector<char> leg(kDofCount, 0);
    for (std::size_t u = 0; u < f.legs.units(); ++u) {
      const auto &unit = f.legs.unit(u);
      for (int d = 0; d < unit.dof_count; ++d) {
        const int i = unit.dof[d];
        const double arm = f.legs.lever_mm(u, d, f.q[static_cast<std::size_t>(i)]);
        const double t = unit.reading.force_uN * arm * body.muscle_length_ratio * 1e-9 *
                         nm_webots::fly::torque_scale();
        raw[static_cast<std::size_t>(i)] += t;
        tq[static_cast<std::size_t>(i)] += cf_gain(i, t);
        leg[static_cast<std::size_t>(i)] = 1;
      }
    }
    for (const auto &dm : f.legs.direct()) {
      const double t = dm.per_unit * f.legs.activation(static_cast<std::size_t>(dm.output));
      raw[static_cast<std::size_t>(dm.dof)] += t;
      tq[static_cast<std::size_t>(dm.dof)] += cf_gain(dm.dof, t);
      leg[static_cast<std::size_t>(dm.dof)] = 1;
    }
    double diff = 0.0;
    for (int i = 0; i < kDofCount; ++i) {
      const auto k = static_cast<std::size_t>(i);
      if (!leg[k] || f.act[k] < 0 || kDofs[i].kinematic)
        continue;
      const double mx = f.legs.torque_limit(i);
      diff = std::max(diff, std::fabs(std::clamp(raw[k], -mx, mx) - f.torque[k]) / mx);
      f.torque[k] = std::clamp(tq[k], -mx, mx);
      w.d->ctrl[f.act[k]] = f.torque[k];
    }
    // the recomputation without the gains must be the muscles' own torque
    if (cf_checks++ < 3 || diff > 1e-9)
      if (cf_checks < 50)
        std::printf("     counterfactual check: the leg torques recomputed without the gains differ by %.2e of the clamp\n",
                    diff);
  }

  // Posture error (rad): rms and max over the driven DOFs, against the target.
  std::pair<double, double> posture_error() const {
    double s = 0.0, mx = 0.0;
    const Fly &f = w.fly[who];
    for (int i : posture_dofs) {
      const double e = std::fabs(w.d->qpos[f.qadr[i]] - posture_target[static_cast<std::size_t>(i)]);
      s += e * e;
      mx = std::max(mx, e);
    }
    return {posture_dofs.empty() ? 0.0 : std::sqrt(s / posture_dofs.size()), mx};
  }

  // The wall poses' clearances after set-down (real mm): the fly's lowest geom over the
  // table and its highest under the lid.
  double floor_gap_mm = -1.0, lid_gap_mm = -1.0;
  // Lowest and highest point of the fly's colliding geoms (model m, world z), from their
  // bounding boxes.
  std::pair<double, double> z_extent() {
    const int root = w.m->body_rootid[fly().root];
    double lo = 1e9, hi = -1e9;
    for (int g = 0; g < w.m->ngeom; ++g) {
      if (w.m->body_rootid[w.m->geom_bodyid[g]] != root || (w.m->geom_contype[g] == 0 && w.m->geom_conaffinity[g] == 0))
        continue;
      const mjtNum *c = w.m->geom_aabb + 6 * g, *h = c + 3, *x = w.d->geom_xpos + 3 * g, *r = w.d->geom_xmat + 9 * g;
      for (int k = 0; k < 8; ++k) {
        const double p[3] = {c[0] + ((k & 1) ? h[0] : -h[0]), c[1] + ((k & 2) ? h[1] : -h[1]),
                             c[2] + ((k & 4) ? h[2] : -h[2])};
        const double z = x[2] + r[6] * p[0] + r[7] * p[1] + r[8] * p[2];
        lo = std::min(lo, z);
        hi = std::max(hi, z);
      }
    }
    return {lo, hi};
  }

  // A geom's extent along the unit vector `up` (world): its lowest and highest points as
  // heights along `up` from the world origin. Meshes by their vertices (in the geom frame),
  // primitives exactly, anything else by its bounding box.
  std::pair<double, double> geom_span(int g, const V &up) {
    const mjtNum *x = w.d->geom_xpos + 3 * g, *R = w.d->geom_xmat + 9 * g;
    const mjtNum *s = w.m->geom_size + 3 * g;
    const double c = up[0] * x[0] + up[1] * x[1] + up[2] * x[2];
    const V u{R[0] * up[0] + R[3] * up[1] + R[6] * up[2], R[1] * up[0] + R[4] * up[1] + R[7] * up[2],
              R[2] * up[0] + R[5] * up[1] + R[8] * up[2]};  // up in the geom frame
    double h = 0.0;
    switch (w.m->geom_type[g]) {
    case mjGEOM_SPHERE:
      h = s[0];
      break;
    case mjGEOM_CAPSULE:
      h = std::fabs(u[2]) * s[1] + s[0];
      break;
    case mjGEOM_CYLINDER:
      h = std::fabs(u[2]) * s[1] + s[0] * std::sqrt(std::max(0.0, 1.0 - u[2] * u[2]));
      break;
    case mjGEOM_BOX:
      h = std::fabs(u[0]) * s[0] + std::fabs(u[1]) * s[1] + std::fabs(u[2]) * s[2];
      break;
    case mjGEOM_ELLIPSOID:
      h = std::sqrt(u[0] * u[0] * s[0] * s[0] + u[1] * u[1] * s[1] * s[1] + u[2] * u[2] * s[2] * s[2]);
      break;
    case mjGEOM_MESH: {
      const int id = w.m->geom_dataid[g];
      double lo = 1e9, hi = -1e9;
      const float *v = w.m->mesh_vert + 3 * w.m->mesh_vertadr[id];
      for (int k = 0; k < w.m->mesh_vertnum[id]; ++k, v += 3) {
        const double z = c + u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
        lo = std::min(lo, z);
        hi = std::max(hi, z);
      }
      return {lo, hi};
    }
    default: {
      const mjtNum *a = w.m->geom_aabb + 6 * g;
      const double cc = c + u[0] * a[0] + u[1] * a[1] + u[2] * a[2];
      h = std::fabs(u[0]) * a[3] + std::fabs(u[1]) * a[4] + std::fabs(u[2]) * a[5];
      return {cc - h, cc + h};
    }
    }
    return {c - h, c + h};
  }
  // The part of the fly a geom belongs to, by its name: "foot" (tarsus, pretarsus, pad),
  // "coxa", "femur", "tibia", "abdomen", "head", "thorax", "mouthparts" or "other".
  static std::string part_of(const std::string &name) {
    for (const char *k : {"_pad", "_tarsus", "pretarsus", "claw"})
      if (name.find(k) != std::string::npos)
        return "foot";
    for (const char *k : {"coxa", "femur", "tibia", "abdomen", "head", "thorax"})
      if (name.find(k) != std::string::npos)
        return k;
    for (const char *k : {"haustellum", "labellum", "rostrum", "proboscis"})
      if (name.find(k) != std::string::npos)
        return "mouthparts";
    return "other";
  }
  static constexpr const char *kParts[] = {"coxa", "femur", "tibia", "abdomen", "head", "thorax", "mouthparts", "other"};
  // The lowest point of each part of the fly under test along `up`, as heights along `up`
  // above the plane through `at` (model m): colliders only.
  std::map<std::string, double> part_lows(const V &up, const V &at) {
    std::map<std::string, double> low;
    const int root = w.m->body_rootid[fly().root];
    for (int g = 0; g < w.m->ngeom; ++g) {
      if (w.m->body_rootid[w.m->geom_bodyid[g]] != root || (w.m->geom_contype[g] == 0 && w.m->geom_conaffinity[g] == 0))
        continue;
      const char *n = mj_id2name(w.m, mjOBJ_GEOM, g);
      const std::string part = part_of(n ? n : "");
      if (part == "foot")
        continue;
      const double z = geom_span(g, up).first - dot(at, up);
      auto it = low.find(part);
      if (it == low.end() || z < it->second)
        low[part] = z;
    }
    return low;
  }
  // The thorax cuticle (the visual mesh <prefix>thorax_vis0) along `up` above the plane
  // through `at`: {ventral bottom, dorsal top} (model m), as tip_audit.py reports them.
  std::pair<double, double> thorax_span(const V &up, const V &at) {
    const int g = mj_name2id(w.m, mjOBJ_GEOM, (fly().prefix + "thorax_vis0").c_str());
    if (g < 0)
      return {-1.0, -1.0};
    const auto [lo, hi] = geom_span(g, up);
    return {lo - dot(at, up), hi - dot(at, up)};
  }

  // Bench::design_clearance: the clearance pose of fly s (see posture "clearance"), measured by
  // the model's kinematics alone (no dynamics: the fly floats upright with its legs set).
  void design_clearance(int s) {
    Clearance &c = clearance[static_cast<std::size_t>(s)];
    if (c.done)
      return;
    const int saved_who = who;
    const std::string saved_posture = posture;
    who = s;
    Fly &f = fly();
    std::copy(rest.begin(), rest.end(), w.d->qpos);
    mjtNum *q = w.d->qpos + f.free_qpos;
    q[3] = 1.0, q[4] = q[5] = q[6] = 0.0;  // upright
    posture = "standing";
    posture_setup();
    const std::vector<double> base = posture_target;
    std::array<int, 6> ctr{-1, -1, -1, -1, -1, -1}, fti{-1, -1, -1, -1, -1, -1};
    for (int i : posture_dofs) {
      const int l = dof_leg(i);
      if (l >= 0 && is_dof(i, "_ctr_pitch"))
        ctr[static_cast<std::size_t>(l)] = i;
      if (l >= 0 && is_dof(i, "_fti"))
        fti[static_cast<std::size_t>(l)] = i;
    }
    struct Geo {
      double root = 0, com = 0, bottom = 0, top = 0, tilt_deg = 0, spread = 0, lowest_pad = 0;
      std::array<double, 6> pad{};
      std::map<std::string, double> parts;
      int clamped_ctr = 0, clamped_fti = 0;
    };
    const auto pose_at = [&](double dc, double df) {
      Geo g;
      for (int i : posture_dofs)
        w.d->qpos[f.qadr[static_cast<std::size_t>(i)]] = base[static_cast<std::size_t>(i)];
      for (std::size_t l = 0; l < 6; ++l) {
        for (int pass = 0; pass < 2; ++pass) {
          const int i = pass ? fti[l] : ctr[l];
          const double d = pass ? c.fti_sign[l] * df : c.ctr_sign[l] * dc;
          if (i < 0)
            continue;
          const double b0 = base[static_cast<std::size_t>(i)];
          w.d->qpos[f.qadr[static_cast<std::size_t>(i)]] = clearance_q(i, b0, d);
          (pass ? g.clamped_fti : g.clamped_ctr) += d != 0.0 && clearance_clamped(i, b0, d);
        }
      }
      mj_kinematics(w.m, w.d);
      mj_comPos(w.m, w.d);
      // the least-squares plane z = a + b x + c y through the pads' lowest points
      std::array<V, 6> p{};
      double S[3][3] = {}, r[3] = {};
      g.lowest_pad = 1e9;
      for (int l = 0; l < 6; ++l) {
        const int gid = f.feet.feet()[static_cast<std::size_t>(l)].geom;
        const double z = geom_span(gid, V{0, 0, 1}).first;
        const mjtNum *x = w.d->geom_xpos + 3 * gid;
        p[static_cast<std::size_t>(l)] = {x[0], x[1], z};
        g.lowest_pad = std::min(g.lowest_pad, z);
        const double row[3] = {1.0, x[0], x[1]};
        for (int a = 0; a < 3; ++a) {
          for (int b2 = 0; b2 < 3; ++b2)
            S[a][b2] += row[a] * row[b2];
          r[a] += row[a] * z;
        }
      }
      // solve S k = r (3 x 3, Cramer)
      const auto det3 = [](const double M[3][3]) {
        return M[0][0] * (M[1][1] * M[2][2] - M[1][2] * M[2][1]) - M[0][1] * (M[1][0] * M[2][2] - M[1][2] * M[2][0]) +
               M[0][2] * (M[1][0] * M[2][1] - M[1][1] * M[2][0]);
      };
      const double D = det3(S);
      double k[3] = {g.lowest_pad, 0.0, 0.0};
      if (std::fabs(D) > 1e-30)
        for (int a = 0; a < 3; ++a) {
          double M[3][3];
          for (int i2 = 0; i2 < 3; ++i2)
            for (int j2 = 0; j2 < 3; ++j2)
              M[i2][j2] = j2 == a ? r[i2] : S[i2][j2];
          k[a] = det3(M) / D;
        }
      V n{-k[1], -k[2], 1.0};
      n = n * (1.0 / norm(n));
      const V at{0.0, 0.0, k[0]};
      const V root = point(w.d->xpos + 3 * f.root);
      g.root = dot(root + at * -1.0, n);
      g.com = dot(point(w.d->subtree_com + 3 * w.m->body_rootid[f.root]) + at * -1.0, n);
      std::tie(g.bottom, g.top) = thorax_span(n, at);
      g.tilt_deg = std::acos(std::clamp(n[2], -1.0, 1.0)) * 180.0 / M_PI;
      double lo = 1e9, hi = -1e9;
      for (std::size_t l = 0; l < 6; ++l) {
        g.pad[l] = dot(p[l] + at * -1.0, n);
        lo = std::min(lo, g.pad[l]);
        hi = std::max(hi, g.pad[l]);
      }
      g.spread = hi - lo;
      g.parts = part_lows(n, at);
      return g;
    };
    // each leg's sign: the one that lowers its pad (relative to the upright body)
    c.ctr_sign.fill(0.0);
    c.fti_sign.fill(0.0);
    const Geo g0 = pose_at(0.0, 0.0);
    std::array<double, 6> z0{};
    for (std::size_t l = 0; l < 6; ++l)
      z0[l] = geom_span(f.feet.feet()[l].geom, V{0, 0, 1}).first;
    for (int pass = 0; pass < 2; ++pass)
      for (std::size_t l = 0; l < 6; ++l) {
        const int i = pass ? fti[l] : ctr[l];
        if (i < 0)
          continue;
        for (int i2 : posture_dofs)
          w.d->qpos[f.qadr[static_cast<std::size_t>(i2)]] = base[static_cast<std::size_t>(i2)];
        w.d->qpos[f.qadr[static_cast<std::size_t>(i)]] += 0.01;
        mj_kinematics(w.m, w.d);
        const double dz = geom_span(f.feet.feet()[l].geom, V{0, 0, 1}).first - z0[l];
        (pass ? c.fti_sign : c.ctr_sign)[l] = dz < 0.0 ? 1.0 : -1.0;
      }
    const double target = clearance_target_mm() * kBodyScale * 1e-3;
    const double dir = g0.root < target ? 1.0 : -1.0;
    // one common change, scanned in 0.01 rad steps and then bisected; the CTr first, the FTi
    // only if the CTr cannot reach the height
    const auto solve = [&](bool on_fti, double fixed) {
      double prev = 0.0, hp = on_fti ? pose_at(fixed, 0.0).root : g0.root;
      for (double d = 0.01; d <= 1.5 + 1e-9; d += 0.01) {
        const Geo g = on_fti ? pose_at(fixed, dir * d) : pose_at(dir * d, 0.0);
        if ((g.root - target) * (hp - target) <= 0.0) {
          double a = prev, b2 = d;
          for (int it = 0; it < 40; ++it) {
            const double m2 = 0.5 * (a + b2);
            const double h = (on_fti ? pose_at(fixed, dir * m2) : pose_at(dir * m2, 0.0)).root;
            ((h - target) * (hp - target) <= 0.0 ? b2 : a) = m2;
          }
          return std::pair{dir * 0.5 * (a + b2), true};
        }
        if ((on_fti ? g.clamped_fti : g.clamped_ctr) == 6)  // every leg at its range margin
          break;
        prev = d;
        hp = g.root;
      }
      return std::pair{dir * prev, false};
    };
    std::tie(c.ctr, c.reached) = solve(false, 0.0);
    const char *joints = "CTr pitch, all six legs";
    if (!c.reached) {
      std::tie(c.fti, c.reached) = solve(true, c.ctr);
      joints = "CTr pitch and FTi, all six legs";
    }
    const Geo g1 = pose_at(c.ctr, c.fti);
    c.stand = point(w.d->xpos + 3 * f.root)[2] - g1.lowest_pad;
    const auto mm = [](double x) { return x / kBodyScale * 1e3; };
    std::ostringstream js;
    js.precision(6);
    const auto geo_json = [&](const Geo &g) {
      js << "{\"root_mm\":" << mm(g.root) << ",\"com_mm\":" << mm(g.com) << ",\"thorax_bottom_mm\":" << mm(g.bottom)
         << ",\"thorax_top_mm\":" << mm(g.top) << ",\"pad_plane_tilt_deg\":" << g.tilt_deg
         << ",\"pad_spread_mm\":" << mm(g.spread) << ",\"clamped_ctr\":" << g.clamped_ctr
         << ",\"clamped_fti\":" << g.clamped_fti << ",\"part_lowest_mm\":{";
      bool first = true;
      for (const auto &[k, v] : g.parts) {
        js << (first ? "" : ",") << "\"" << k << "\":" << mm(v);
        first = false;
      }
      js << "}}";
    };
    js << "{\"target_root_mm\":" << clearance_target_mm() << ",\"reached\":" << (c.reached ? "true" : "false")
       << ",\"joints_changed\":\"" << joints << "\",\"ctr_change_deg\":" << c.ctr * 180.0 / M_PI
       << ",\"fti_change_deg\":" << c.fti * 180.0 / M_PI << ",\"rest_root_z_mm\":" << mm(rest[static_cast<std::size_t>(f.free_qpos + 2)])
       << ",\"set_down_root_mm\":" << mm(c.stand) << ",\"legs\":[";
    for (std::size_t l = 0; l < 6; ++l) {
      const auto deg = [&](int i, double d) {
        return i < 0 ? 0.0 : clearance_q(i, base[static_cast<std::size_t>(i)], d) * 180.0 / M_PI;
      };
      js << (l ? "," : "") << "{\"leg\":\"" << nm_webots::fly::kLegPrefix[l] << "\",\"ctr_sign\":" << c.ctr_sign[l]
         << ",\"ctr_standing_deg\":" << deg(ctr[l], 0.0) << ",\"ctr_clearance_deg\":" << deg(ctr[l], c.ctr_sign[l] * c.ctr)
         << ",\"ctr_clamped\":" << (ctr[l] >= 0 && c.ctr != 0.0 && clearance_clamped(ctr[l], base[static_cast<std::size_t>(ctr[l])], c.ctr_sign[l] * c.ctr) ? "true" : "false")
         << ",\"fti_sign\":" << c.fti_sign[l] << ",\"fti_standing_deg\":" << deg(fti[l], 0.0)
         << ",\"fti_clearance_deg\":" << deg(fti[l], c.fti_sign[l] * c.fti) << ",\"pad_above_plane_mm\":" << mm(g1.pad[l]) << "}";
    }
    js << "],\"standing\":";
    geo_json(g0);
    js << ",\"clearance\":";
    geo_json(g1);
    js << ",\"angles\":\"model qpos (anatomical less the neutral angle), deg\",\"reference\":\"the root body's origin "
          "(NeuroMechFly thorax frame) above the least-squares plane of the six pads' lowest points, body upright\"}";
    c.report = js.str();
    c.done = true;
    std::printf("clearance pose %s: %s, CTr %+.2f deg%s, root %.3f mm (standing %.3f mm), CoM %.3f, thorax bottom %.3f, "
                "top %.3f mm; lowest coxa %.3f, abdomen %.3f mm; pad plane tilt %.1f deg, pads spread %.3f mm\n",
                sex_name(s), c.reached ? "reached" : "NOT reached", c.ctr * 180.0 / M_PI,
                c.fti != 0.0 ? (", FTi " + std::to_string(c.fti * 180.0 / M_PI) + " deg").c_str() : "", mm(g1.root),
                mm(g0.root), mm(g1.com), mm(g1.bottom), mm(g1.top), g1.parts.count("coxa") ? mm(g1.parts.at("coxa")) : -1.0,
                g1.parts.count("abdomen") ? mm(g1.parts.at("abdomen")) : -1.0, g1.tilt_deg, mm(g1.spread));
    posture = saved_posture;
    who = saved_who;
    std::copy(rest.begin(), rest.end(), w.d->qpos);
    mj_kinematics(w.m, w.d);
  }
  static const char *sex_name(int i) { return i ? "male" : "female"; }

  // TEST-ONLY torque breakdown of the posture drive's last fit on every driven DOF (test
  // stand_height and the capability rig): the torque asked of the muscles, the static torque
  // the target forces need (CapUse), what the fit's excitations give, the capacity in each
  // direction (every MN at full excitation, the fit's own torque per unit), the MNs at full
  // excitation in each direction, the actuator torque applied, the joint-limit torque and the
  // error from the target. Torques over the DOF's maximum torque.
  struct DofSnap {
    double ask = 0, need = 0, got = 0, cp = 0, cn = 0, use_pos = 0, use_neg = 0, full_pos = 0, full_neg = 0, applied = 0,
           limit = 0, err_deg = 0;
    int mns_pos = 0, mns_neg = 0;
  };
  std::vector<DofSnap> dof_snapshot() {
    Fly &f = fly();
    const auto &body = nm_webots::fly::motor_body(f.male);
    const std::size_t nd = posture_dofs.size(), nm = posture_mns.size();
    std::vector<DofSnap> out(nd);
    if (posture_G.size() != nd * nm)
      return out;
    std::vector<double> lim(static_cast<std::size_t>(w.m->nv), 0.0);
    for (int e = 0; e < w.d->nefc; ++e)
      if (w.d->efc_type[e] == mjCNSTR_LIMIT_JOINT) {
        const int j = w.d->efc_id[e];
        const double qj = w.d->qpos[w.m->jnt_qposadr[j]];
        const double sgn = qj - w.m->jnt_range[2 * j] < w.m->jnt_range[2 * j + 1] - qj ? 1.0 : -1.0;
        lim[static_cast<std::size_t>(w.m->jnt_dofadr[j])] += sgn * w.d->efc_force[e];
      }
    for (std::size_t r = 0; r < nd; ++r) {
      const int i = posture_dofs[r];
      const double mx = body.dofs[i].max_torque_model;
      DofSnap &x = out[r];
      x.ask = r < posture_tau.size() ? posture_tau[r] / mx : 0.0;
      x.need = r < posture_need.size() ? posture_need[r] / mx : 0.0;
      double gp = 0, gn = 0, up = 0, un = 0;
      int fp = 0, fn = 0;
      for (std::size_t c = 0; c < nm; ++c) {
        const double g = posture_G[r * nm + c], e = posture_e[c];
        if (g > 0.0) {
          gp += g, up += g * e, ++x.mns_pos, fp += e > 0.99;
        } else if (g < 0.0) {
          gn += g, un += g * e, ++x.mns_neg, fn += e > 0.99;
        }
      }
      x.got = (up + un) / mx;
      x.cp = gp / mx;
      x.cn = gn / mx;
      x.use_pos = gp > 0.0 ? up / gp : 0.0;
      x.use_neg = gn < 0.0 ? un / gn : 0.0;
      x.full_pos = x.mns_pos ? static_cast<double>(fp) / x.mns_pos : 0.0;
      x.full_neg = x.mns_neg ? static_cast<double>(fn) / x.mns_neg : 0.0;
      const int a = f.act[static_cast<std::size_t>(i)];
      x.applied = a >= 0 ? w.d->actuator_force[a] / mx : 0.0;
      x.limit = lim[static_cast<std::size_t>(f.dadr[static_cast<std::size_t>(i)])] / mx;
      x.err_deg = (w.d->qpos[f.qadr[static_cast<std::size_t>(i)]] - posture_target[static_cast<std::size_t>(i)]) * 180.0 / M_PI;
    }
    return out;
  }
  // The verdict on a torque asked (over the maximum) against the capacity in its direction:
  // "idle" (under 2 % of the maximum), "no muscle in that direction", "beyond capacity" (MNs
  // saturated or not), "fit short" (inside the capacity but the shared MNs did not give it:
  // more than 10 % short) or "met".
  static std::string torque_verdict(double ask, double got, double cp, double cn, double full) {
    if (std::fabs(ask) < 0.02)
      return "idle";
    const double cap = ask > 0.0 ? cp : -cn;
    if (cap < 1e-9)
      return "no muscle in that direction";
    if (std::fabs(ask) > cap)
      return full > 0.5 ? "beyond capacity, MNs saturated" : "beyond capacity";
    if (std::fabs(got - ask) > 0.1 * std::fabs(ask))
      return "fit short inside capacity (MNs shared with other DOFs)";
    return "met";
  }
  // The mean of the snapshots per DOF, as a JSON array, and the shortfall summed over the DOFs
  // by verdict (over each DOF's maximum torque) into *summary (a JSON object).
  void dof_json(std::ostream &o, const std::vector<std::vector<DofSnap>> &snaps, std::string *summary) {
    const std::size_t nd = posture_dofs.size();
    std::vector<DofSnap> m(nd);
    for (const auto &sn : snaps)
      for (std::size_t r = 0; r < nd && r < sn.size(); ++r) {
        const DofSnap &x = sn[r];
        DofSnap &y = m[r];
        y.ask += x.ask, y.need += x.need, y.got += x.got, y.cp += x.cp, y.cn += x.cn, y.use_pos += x.use_pos;
        y.use_neg += x.use_neg, y.full_pos += x.full_pos, y.full_neg += x.full_neg, y.applied += x.applied;
        y.limit += x.limit, y.err_deg += x.err_deg;
        y.mns_pos = x.mns_pos, y.mns_neg = x.mns_neg;
      }
    const double n = std::max<std::size_t>(1, snaps.size());
    std::map<std::string, double> short_ask, short_need;
    o << "[";
    for (std::size_t r = 0; r < nd; ++r) {
      DofSnap &y = m[r];
      for (double *v : {&y.ask, &y.need, &y.got, &y.cp, &y.cn, &y.use_pos, &y.use_neg, &y.full_pos, &y.full_neg,
                        &y.applied, &y.limit, &y.err_deg})
        *v /= n;
      const std::string va = torque_verdict(y.ask, y.got, y.cp, y.cn, y.ask > 0 ? y.full_pos : y.full_neg);
      const double cap_need = y.need > 0 ? y.cp : -y.cn;
      const std::string vn = std::fabs(y.need) < 0.02 ? "idle"
                             : cap_need < 1e-9        ? "no muscle in that direction"
                             : std::fabs(y.need) > cap_need ? "beyond capacity"
                                                            : "inside capacity";
      if (va != "met" && va != "idle")
        short_ask[va] += std::fabs(y.got - y.ask);
      if (vn == "no muscle in that direction")
        short_need[vn] += std::fabs(y.need);
      else if (vn == "beyond capacity")
        short_need[vn] += std::fabs(y.need) - cap_need;
      const auto &body = nm_webots::fly::motor_body(fly().male);
      o << (r ? "," : "") << "{\"dof\":\"" << kDofs[posture_dofs[r]].motor << "\",\"max_torque_model\":"
        << body.dofs[posture_dofs[r]].max_torque_model << ",\"asked\":" << y.ask << ",\"static_need\":" << y.need
        << ",\"fit_gives\":" << y.got << ",\"missing\":" << y.got - y.ask << ",\"capacity_pos\":" << y.cp
        << ",\"capacity_neg\":" << y.cn << ",\"mns_pos\":" << y.mns_pos << ",\"mns_neg\":" << y.mns_neg
        << ",\"use_pos\":" << y.use_pos << ",\"use_neg\":" << y.use_neg << ",\"mns_full_pos\":" << y.full_pos
        << ",\"mns_full_neg\":" << y.full_neg << ",\"applied\":" << y.applied << ",\"joint_limit\":" << y.limit
        << ",\"error_deg\":" << y.err_deg << ",\"verdict_asked\":\"" << va << "\",\"verdict_static_need\":\"" << vn
        << "\"}";
    }
    o << "]";
    if (summary) {
      std::ostringstream s;
      s << "{\"asked_unproduced\":{";
      bool first = true;
      for (const auto &[k, v] : short_ask) {
        s << (first ? "" : ",") << "\"" << k << "\":" << v;
        first = false;
      }
      s << "},\"static_need_unproducible\":{";
      first = true;
      for (const auto &[k, v] : short_need) {
        s << (first ? "" : ",") << "\"" << k << "\":" << v;
        first = false;
      }
      s << "},\"units\":\"sum over DOFs of torque over each DOF's maximum torque\"}";
      *summary = s.str();
    }
  }

  Bench(const std::string &model, const std::string &fl, const std::string &ml) {
    w.eye_ms = 0.0;
    // The abdomen hangs on its passive hinge, as in the closed loop: the ESTIMATED stiffness
    // and damping of the body XMLs (fly_pair_world.cpp, "Estimated: the abdomen hinge"; its
    // MNs still drive nothing). Up to round 11 it had flybody's 7.1e-10 N m/rad real, which
    // cannot carry its weight (about 2.6e-9 N m): free, it sank onto the surface and bore
    // about 0.6 body weights, so rounds 10 and 11 held it with the fixture below and are
    // superseded (without the hinge). FOOT_TEST_ABDOMEN_FIXTURE=1 (test fixture, never in the
    // closed loop): abdomen_pitch held at its rest angle by a joint equality (time constant
    // 0.5 ms model, 8 steps; under its weight it gives about 4e-4 rad), the round 10-11
    // condition.
    const char *af = std::getenv("FOOT_TEST_ABDOMEN_FIXTURE");
    const bool abdomen_fixture = af && std::atoi(af) != 0;
    if (abdomen_fixture)
      w.joint_locks.push_back({"abdomen_pitch", 5e-4, 1.0});
    // FOOT_DIAG_LOCK_JOINTS (diagnostics only): more joints held, comma-separated name
    // suffixes ("_utr": the pretarsus slides, 4d chatter diagnostic 1), at the stiffest
    // reference the step allows (2 steps)
    if (const char *e = std::getenv("FOOT_DIAG_LOCK_JOINTS")) {
      const std::string list = std::string(e) + ",";
      for (std::size_t a = 0, c; (c = list.find(',', a)) != std::string::npos; a = c + 1)
        if (c > a)
          w.joint_locks.push_back({list.substr(a, c - a), 1.25e-4, 1.0});
    }
    w.load(model);
    int abdomen_locks = 0, other_locks = 0;
    for (const std::string &j : w.locked_joints)
      (j.find("abdomen_pitch") != std::string::npos ? abdomen_locks : other_locks)++;
    abdomen_held = abdomen_locks;
    // Sensitivity test only: FOOT_TEST_ABDOMEN_K_SCALE, the estimated hinge stiffness and its
    // damping times this (the same relaxation time c / k); FOOT_TEST_ABDOMEN_C_SCALE, the
    // damping alone times this
    double k_scale = 1.0, c_scale = 1.0;
    if (const char *e = std::getenv("FOOT_TEST_ABDOMEN_K_SCALE"))
      k_scale = std::atof(e);
    if (const char *e = std::getenv("FOOT_TEST_ABDOMEN_C_SCALE"))
      c_scale = std::atof(e);
    abdomen_k_scale = k_scale;
    abdomen_c_scale = c_scale;
    for (int j = 0; j < w.m->njnt; ++j) {
      const char *n = mj_id2name(w.m, mjOBJ_JOINT, j);
      if (!n || std::string(n).find("abdomen_pitch") == std::string::npos)
        continue;
      w.m->jnt_stiffness[j] *= k_scale;
      w.m->dof_damping[w.m->jnt_dofadr[j]] *= k_scale * c_scale;
      const double s4 = std::pow(nm_webots::fly::kBodyScale, 4.0);
      std::printf("abdomen hinge %s: stiffness %.3e N m/rad, damping %.3e N m s/rad real (estimated, k x %.3g, c x "
                  "%.3g)%s\n",
                  n, w.m->jnt_stiffness[j] / s4,
                  w.m->dof_damping[w.m->jnt_dofadr[j]] / (s4 * std::sqrt(nm_webots::fly::kBodyScale)), k_scale,
                  k_scale * c_scale, abdomen_fixture ? ", held by the fixture" : "");
    }
    std::printf("test fixture: abdomen_pitch %s (%d joints); hold results up to round 11 had no hinge and are "
                "superseded\n",
                abdomen_fixture ? "held at its rest angle (FOOT_TEST_ABDOMEN_FIXTURE)" : "free on its passive hinge",
                abdomen_locks);
    if (other_locks)
      std::printf("diag: %d more joints held (FOOT_DIAG_LOCK_JOINTS %s)\n", other_locks, std::getenv("FOOT_DIAG_LOCK_JOINTS"));
    w.setup_fly(w.fly[0], "f_", false, fl);
    w.setup_fly(w.fly[1], "m_", true, ml);
    diag_overrides();
    rest.assign(w.d->qpos, w.d->qpos + w.m->nq);
    if (const char *e = std::getenv("FOOT_DIAG_CF"); e && *e) {  // TEST-ONLY counterfactual
      cf = e;
      if (cf != "sym" && cf != "flexpro" && cf != "az") {
        std::fprintf(stderr, "FOOT_DIAG_CF: \"sym\", \"flexpro\" or \"az\"\n");
        std::exit(2);
      }
      std::printf("TEST-ONLY counterfactual FOOT_DIAG_CF=%s: leg muscle capacity changed, never shipped\n", e);
    }
    if (const char *e = std::getenv("FOOT_TEST_POSTURE"); e && *e) {
      posture = e;
      if (posture != "neutral" && posture != "standing" && posture != "clearance") {
        std::fprintf(stderr, "FOOT_TEST_POSTURE: \"standing\", \"clearance\" or \"neutral\"\n");
        std::exit(2);
      }
      std::printf("test fixture: posture drive (%s) in the leg MNs%s; a case with tone keeps its adductor train, "
                  "the drive the other leg MNs\n", posture.c_str(),
                  posture == "standing" ? ": derived: NeuroMechFly v2 neutral pose; front FTi measured (Dallmann "
                                          "2025, tethered resting on a ball, PMID 40963018); no wall or ceiling "
                                          "posture data exist for any fly"
                                        : " (diagnostic: the NeuroMechFly v2 neutral pose)");
    }
  }
  int abdomen_held = 0;
  double abdomen_k_scale = 1.0;  // FOOT_TEST_ABDOMEN_K_SCALE
  double abdomen_c_scale = 1.0;  // FOOT_TEST_ABDOMEN_C_SCALE

  // Normal force on the fly's body from anything not of the fly, body weights: every geom of
  // it that is not a leg's (head, thorax, abdomen, mouthparts). The abdomen's part goes to
  // *abdomen and the geom bearing most to *top. "Held" means none of it.
  double body_bearing_bw(double *abdomen = nullptr, std::string *top = nullptr) {
    const int root = w.m->body_rootid[fly().root];
    double sum = 0.0, abd = 0.0, best = 0.0;
    for (int c = 0; c < w.d->ncon; ++c) {
      const mjContact &con = w.d->contact[c];
      if (con.efc_address < 0)
        continue;
      for (int side = 0; side < 2; ++side) {
        const int mine = con.geom[side], other = con.geom[1 - side];
        if (w.m->body_rootid[w.m->geom_bodyid[mine]] != root || w.m->body_rootid[w.m->geom_bodyid[other]] == root)
          continue;
        const char *n = mj_id2name(w.m, mjOBJ_GEOM, mine);
        const std::string name = n ? n : "";
        bool leg = false;
        for (const char *l : kLegPrefix)
          leg = leg || name.find(std::string("_") + l + "_") != std::string::npos;
        if (leg)
          continue;
        mjtNum f[6];
        mj_contactForce(w.m, w.d, c, f);
        const double bw = std::max(0.0, static_cast<double>(f[0])) / weight;
        sum += bw;
        if (name.find("abdomen") != std::string::npos)
          abd += bw;
        if (top && bw > best) {
          best = bw;
          *top = name;
        }
      }
    }
    if (abdomen)
      *abdomen = abd;
    return sum;
  }

  // Diagnostic overrides from the environment (FOOT_DIAG_*), for the diag cases only: the
  // tests run on the model and foot law as they are.
  void diag_overrides() {
    const auto env = [](const char *k) { return std::getenv(k); };
    if (const char *s = env("FOOT_DIAG_SOLIMP")) {  // "d0 dmax width" of the foot colliders
      double v[3];
      if (std::sscanf(s, "%lf %lf %lf", &v[0], &v[1], &v[2]) == 3)
        for (int g = 0; g < w.m->ngeom; ++g) {
          const char *n = mj_id2name(w.m, mjOBJ_GEOM, g);
          const std::string name = n ? n : "";
          if (name.find("_pad") != std::string::npos || name.find("_tarsus") != std::string::npos)
            for (int k = 0; k < 3; ++k)
              w.m->geom_solimp[mjNIMP * g + k] = v[k];
        }
    }
    if (const char *s = env("FOOT_DIAG_SOLIMP_PAD")) {  // "d0 dmax width" of the pads only
      double v[3];
      if (std::sscanf(s, "%lf %lf %lf", &v[0], &v[1], &v[2]) == 3)
        for (int g = 0; g < w.m->ngeom; ++g) {
          const char *n = mj_id2name(w.m, mjOBJ_GEOM, g);
          const std::string name = n ? n : "";
          if (name.find("_pad") != std::string::npos)
            for (int k = 0; k < 3; ++k)
              w.m->geom_solimp[mjNIMP * g + k] = v[k];
        }
    }
    if (const char *s = env("FOOT_DIAG_TIMESTEP"))  // s
      w.m->opt.timestep = std::atof(s);
    if (const char *s = env("FOOT_DIAG_NOSLIP"))
      w.m->opt.noslip_iterations = std::atoi(s);
    if (const char *s = env("FOOT_DIAG_CONE"))
      w.m->opt.cone = std::atoi(s);
    if (const char *s = env("FOOT_DIAG_IMPRATIO"))
      w.m->opt.impratio = std::atof(s);
    if (const char *s = env("FOOT_DIAG_NOSLIP_TOL"))  // MuJoCo's noslip early-exit tolerance
      w.m->opt.noslip_tolerance = std::atof(s);
    if (const char *s = env("FOOT_DIAG_SOLVER_TOL"))  // the main solver's tolerance
      w.m->opt.tolerance = std::atof(s);
    if (const char *s = env("FOOT_DIAG_PEEL_DEG"))
      w.foot_cfg.peel_deg = std::atof(s);
    if (const char *s = env("FOOT_DIAG_SHEARLAW"))  // 0: the earlier, shear-blind law
      w.foot_cfg.shear_sensitive = std::atoi(s) != 0;
    if (const char *s = env("FOOT_DIAG_TENSILE_MU_CAP"))  // 0: friction on the net normal only
      w.foot_cfg.tensile_mu_cap = std::atof(s);
    if (const char *s = env("FOOT_DIAG_UNFOLD_GAIN"))  // 1: no passive unfolding (before 4b)
      w.foot_cfg.unfold_gain = std::atof(s);
    if (const char *s = env("FOOT_DIAG_UNFOLD_REF_BW"))
      w.foot_cfg.unfold_ref_bw = std::atof(s);
    if (const char *s = env("FOOT_DIAG_LTM_TENDON"))  // 0: no claw flexor pull on the pretarsus
      w.foot_cfg.ltm_tendon = std::atoi(s) != 0;
    if (const char *s = env("FOOT_DIAG_ATTACH_MS"))
      w.foot_cfg.attach_ms = std::atof(s);
    if (const char *s = env("FOOT_DIAG_SHEAR"))
      w.foot_cfg.shear_ratio = std::atof(s);
    if (const char *s = env("FOOT_DIAG_LTM_TITA"))
      ltm_tita_scale = std::atof(s);
    if (const char *s = env("FOOT_DIAG_PASSIVE"))
      w.foot_cfg.passive_fraction = std::atof(s);
    if (const char *s = env("FOOT_DIAG_BAND"))
      w.foot_cfg.band_falloff = std::atoi(s) != 0;
    if (const char *s = env("FOOT_DIAG_BAND_REF"))  // "geom": the band from the geometric surface
      w.foot_cfg.band_from_contact = std::string(s) != "geom";
    if (const char *s = env("FOOT_DIAG_ARMATURE"))  // on every TiTa and TaTa joint
      for (int j = 0; j < w.m->njnt; ++j) {
        const char *n = mj_id2name(w.m, mjOBJ_JOINT, j);
        const std::string name = n ? n : "";
        if (name.find("_tita") != std::string::npos || name.find("_tata") != std::string::npos)
          w.m->dof_armature[w.m->jnt_dofadr[j]] = std::atof(s);
      }
    if (const char *s = env("FOOT_DIAG_UTR_SOLREF")) {  // the pretarsus slides' limit time constant, s (model)
      int n = 0;
      for (int j = 0; j < w.m->njnt; ++j) {
        const char *nm = mj_id2name(w.m, mjOBJ_JOINT, j);
        const std::string name = nm ? nm : "";
        if (name.size() > 4 && name.compare(name.size() - 4, 4, "_utr") == 0) {
          w.m->jnt_solref[mjNREF * j] = std::atof(s);
          ++n;
        }
      }
      std::printf("diag: %d pretarsus slide limits at solref %s s\n", n, s);
    }
    std::printf("diag overrides: solimp %s noslip %d (tol %g, solver tol %g) cone %d impratio %g peel %g attach %g shear %g ltm_tita %g passive %g band %d armature %s tensile_mu_cap %g ltm_tendon %d band_from_contact %d unfold %g/%g bw\n",
                env("FOOT_DIAG_SOLIMP") ? env("FOOT_DIAG_SOLIMP") : "-", w.m->opt.noslip_iterations,
                w.m->opt.noslip_tolerance, w.m->opt.tolerance, w.m->opt.cone, w.m->opt.impratio, w.foot_cfg.peel_deg, w.foot_cfg.attach_ms,
                w.foot_cfg.shear_ratio, ltm_tita_scale, w.foot_cfg.passive_fraction,
                static_cast<int>(w.foot_cfg.band_falloff), env("FOOT_DIAG_ARMATURE") ? env("FOOT_DIAG_ARMATURE") : "-",
                w.foot_cfg.tensile_mu_cap, static_cast<int>(w.foot_cfg.ltm_tendon),
                static_cast<int>(w.foot_cfg.band_from_contact), w.foot_cfg.unfold_gain, w.foot_cfg.unfold_ref_bw);
  }
  Fly &fly() { return w.fly[who]; }
  Fly &other() { return w.fly[1 - who]; }

  void park_other() {
    const Fly &o = other();
    mjtNum *q = w.d->qpos + o.free_qpos;
    const double at[7] = {0.3, -0.3, rest[static_cast<std::size_t>(o.free_qpos + 2)], 1, 0, 0, 0};
    std::copy(at, at + 7, q);
    std::fill(w.d->qvel + o.free_qvel, w.d->qvel + o.free_qvel + 6, 0.0);
  }

  void reset(int fly_index, const Pose &p, bool adhesion) {
    who = fly_index;
    mj_resetData(w.m, w.d);
    std::copy(rest.begin(), rest.end(), w.d->qpos);
    w.now_ms = 0.0;
    ltm_hz = ltm_next_ms = 0.0;
    flexor_hz = flexor_next_ms = 0.0;
    for (Fly &f : w.fly) {
      // fresh muscles, drive, senses and feet
      f.legs.configure(f.map, f.male);
      f.proboscis.configure(f.map, f.male);
      f.wings = FlyWingMuscles{};
      f.wings.set_sex(f.male);
      f.wings.configure(f.map);
      f.wings.set_song(true);
      f.rate_drive.configure(f.map, f.male);
      f.drive.resize(f.out_labels.size());
      f.senses.configure(f.sens_labels, f.male);
      nm_fly_feet::FootConfig cfg = w.foot_cfg;
      cfg.adhesion = adhesion;
      f.feet.configure(w.m, f.prefix, f.map, cfg);
      f.started = false;
    }
    Fly &f = fly();
    if (posture == "clearance") {  // designed once per fly on the model's kinematics
      design_clearance(fly_index);
      std::copy(rest.begin(), rest.end(), w.d->qpos);
    }
    posture_setup();
    cf_setup();
    weight = body_weight_model_n(f.male);
    stand = rest[static_cast<std::size_t>(f.free_qpos + 2)];
    if (posture == "clearance") {  // set down in the pose, the lowest pad just off the surface
      for (int i : posture_dofs)
        w.d->qpos[f.qadr[static_cast<std::size_t>(i)]] = posture_target[static_cast<std::size_t>(i)];
      stand = clearance[static_cast<std::size_t>(fly_index)].stand + kClearanceSetDownMm * kBodyScale * 1e-3;
    }
    const V x = p.ahead, z = p.normal, y = cross(z, x);
    const mjtNum r[9] = {x[0], y[0], z[0], x[1], y[1], z[1], x[2], y[2], z[2]};
    mjtNum *q = w.d->qpos + f.free_qpos;
    const V at = p.at + p.normal * (stand + p.clear);
    std::copy(at.begin(), at.end(), q);
    mju_mat2Quat(q + 3, r);
    park_other();
    gravity(p.normal * -1.0);
    mj_forward(w.m, w.d);
    floor_gap_mm = lid_gap_mm = -1.0;
    if (p.name.rfind("wall", 0) == 0) {
      // On the wall the fly is centred in the chamber's height (legs and all), so that at the
      // start nothing but the wall is near it: the floor and the lid are as far as they can be.
      const auto [lo, hi] = z_extent();
      q[2] += kLidUnderside / 2.0 - (lo + hi) / 2.0;
      mj_forward(w.m, w.d);
      const auto [lo1, hi1] = z_extent();
      floor_gap_mm = lo1 / kBodyScale * 1e3;
      lid_gap_mm = (kLidUnderside - hi1) / kBodyScale * 1e3;
    }
  }

  void gravity(const V &dir) {
    for (int i = 0; i < 3; ++i)
      w.m->opt.gravity[i] = 9.81 * dir[static_cast<std::size_t>(i)];
  }

  // One physics step; `extra` may add forces or joint torques after the muscles' own.
  void step(const std::function<void()> &extra = {}) {
    const double dt_ms = w.m->opt.timestep * 1e3;
    if (ltm_hz > 0.0 && w.now_ms >= ltm_next_ms) {
      for (const auto &foot : fly().feet.feet())
        for (int o : foot.ltm)
          fly().rate_drive.spike(static_cast<std::size_t>(o), w.now_ms);
      ltm_next_ms = w.now_ms + 1000.0 / ltm_hz;
    }
    posture_step();
    if (flexor_hz > 0.0 && w.now_ms >= flexor_next_ms) {
      for (int o : tone_mns())
        fly().rate_drive.spike(static_cast<std::size_t>(o), w.now_ms);
      flexor_next_ms = w.now_ms + 1000.0 / flexor_hz;
    }
    for (Fly &f : w.fly)
      w.pre_step(f, dt_ms);
    cf_apply();  // TEST-ONLY counterfactual (FOOT_DIAG_CF); nothing without it
    if (ltm_tita_scale != 1.0) {  // diagnostic: the LTM's own TiTa torque scaled
      Fly &f = fly();
      for (const auto &dm : f.legs.direct())
        for (const auto &foot : f.feet.feet())
          if (std::find(foot.ltm.begin(), foot.ltm.end(), dm.output) != foot.ltm.end() &&
              f.act[static_cast<std::size_t>(dm.dof)] >= 0)
            w.d->ctrl[f.act[static_cast<std::size_t>(dm.dof)]] -=
                (1.0 - ltm_tita_scale) * dm.per_unit * f.legs.activation(static_cast<std::size_t>(dm.output));
    }
    if (extra)
      extra();
    park_other();
    mj_step(w.m, w.d);
    w.now_ms += dt_ms;
    w.gather(fly(), other(), dt_ms);
  }
  void run(double real_ms, const std::function<void()> &extra = {}) {
    const long n = std::lround(real_ms * time_stretch() / (w.m->opt.timestep * 1e3));
    for (long i = 0; i < n; ++i)
      step(extra);
  }

  // A force of `down` N towards -z on a foot's pad (applied at the pad's centre).
  void pull_pad(const nm_fly_feet::FlyFeet::Foot &foot, double down) { pull_pad(foot, down, V{0, 0, -1}); }
  // pulls the pad's centre with `size` along the unit vector `dir`
  void pull_pad(const nm_fly_feet::FlyFeet::Foot &foot, double size, const V &dir) {
    mjtNum *x = w.d->xfrc_applied + 6 * foot.body;
    const V arm = point(w.d->geom_xpos + 3 * foot.geom) + point(w.d->xipos + 3 * foot.body) * -1.0;
    const V force = dir * size, torque = cross(arm, force);
    std::copy(force.begin(), force.end(), x);
    std::copy(torque.begin(), torque.end(), x + 3);
  }

  V thorax() { return point(w.d->xpos + 3 * fly().root); }
  static V point(const mjtNum *p) { return {p[0], p[1], p[2]}; }
  // Some part of the fly touches a world geom other than the pose's surface (it slid or fell
  // onto the floor, the lid or another wall box).
  bool off_surface(const std::string &pose) { return off_surface_geom(pose) >= 0; }
  // the world geom it touches (-1: none)
  int off_surface_geom(const std::string &pose) {
    const int root = w.m->body_rootid[fly().root];
    for (int c = 0; c < w.d->ncon; ++c) {
      const mjContact &con = w.d->contact[c];
      for (int side = 0; side < 2; ++side) {
        const int mine = con.geom[side], other = con.geom[1 - side];
        if (w.m->body_rootid[w.m->geom_bodyid[mine]] != root || con.dist > 0.0)
          continue;
        const int other_root = w.m->body_rootid[w.m->geom_bodyid[other]];
        if (other_root == root || other_root == w.m->body_rootid[this->other().root])
          continue;
        if (!on_pose_surface(w.m, other, pose))
          return other;
      }
    }
    return -1;
  }
  int pads_on() {
    int n = 0;
    for (const auto &f : fly().feet.feet())
      n += f.touching;
    return n;
  }
  // Which pads touch the pose's own surface (a contact with it, within the pad's margin).
  std::array<bool, 6> pads_on_surface(const std::string &pose) {
    std::array<bool, 6> on{};
    const auto &feet = fly().feet.feet();
    for (int c = 0; c < w.d->ncon; ++c) {
      const mjContact &con = w.d->contact[c];
      for (int side = 0; side < 2; ++side)
        for (std::size_t i = 0; i < feet.size(); ++i)
          if (con.geom[side] == feet[i].geom && on_pose_surface(w.m, con.geom[1 - side], pose))
            on[i] = true;
    }
    return on;
  }
  V pad_at(int leg) { return point(w.d->geom_xpos + 3 * fly().feet.feet()[static_cast<std::size_t>(leg)].geom); }
  double hold() {  // summed holding force, body weights
    double s = 0.0;
    for (const auto &f : fly().feet.feet())
      s += f.force;
    return s / weight;
  }
  double speed() {
    const mjtNum *v = w.d->qvel + fly().free_qvel;
    return std::sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
  }
  bool finite() {
    for (int i = 0; i < w.m->nq; ++i)
      if (!std::isfinite(w.d->qpos[i]))
        return false;
    return true;
  }
  // Set down on the pose's surface, then gravity turned to true vertical.
  // The tilt's duration (real ms): FOOT_TEST_TILT_MS, 70 by default (the stress test); the
  // slow tilt of the main hold test is 2000.
  static double tilt_real_ms() {
    const char *e = std::getenv("FOOT_TEST_TILT_MS");
    return e ? std::max(1.0, std::atof(e)) : 70.0;
  }
  void tilt(const Pose &p, const std::function<void()> &each = {}) {
    run(140.0, each);
    const V from = p.normal * -1.0, to{0, 0, -1};
    const double angle = std::acos(std::clamp(dot(from, to), -1.0, 1.0));
    if (angle < 1e-6)
      return;
    V axis = cross(from, to);
    if (norm(axis) < 1e-6)  // over the lid: turn over the fly's side
      axis = p.ahead;
    axis = axis * (1.0 / norm(axis));
    const double tilt_ms = tilt_real_ms();
    const double t0 = w.now_ms, dur = tilt_ms * time_stretch();
    run(tilt_ms, [&] {
      const double a = angle * std::min(1.0, (w.now_ms - t0) / dur);
      gravity(from * std::cos(a) + cross(axis, from) * std::sin(a));
      if (each)
        each();
    });
    gravity(to);
  }
};

struct Trace {
  std::ofstream f;
  long every, k = 0, frame = 0;
  Trace(Bench &b, const std::string &path, const std::string &label, long every_steps) : f(path), every(every_steps) {
    f << "{\"schema\":\"fly-pair-physics-v2\",\"physics_test\":\"" << label << "\",\"nq\":" << b.w.m->nq
      << ",\"timestep_ms\":" << b.w.m->opt.timestep * 1e3 << ",\"frame_ms\":"
      << static_cast<double>(every) * b.w.m->opt.timestep * 1e3 << ",\"trace_every_frames\":1}\n";
    f.precision(9);
  }
  void operator()(Bench &b) {
    if (k++ % every)
      return;
    f << "{\"frame\":" << frame++ << ",\"time_s\":" << b.w.now_ms * 1e-3 << ",\"qpos\":[";
    for (int i = 0; i < b.w.m->nq; ++i)
      f << (i ? "," : "") << b.w.d->qpos[i];
    f << "]}\n";
  }
};

const char *sex(int i) { return i ? "male" : "female"; }

// FOOT_DIAG_ONLY: comma-separated case names (diagnostics only; the tests run every case)
bool diag_only(const std::string &name) {
  const char *e = std::getenv("FOOT_DIAG_ONLY");
  if (!e)
    return true;
  std::string list = std::string(",") + e + ",";
  return list.find("," + name + ",") != std::string::npos;
}

// Standing on the floor, on the wall (head up, down, sideways) and under the lid, for 1 s of
// fly time after the tilt.
void test_hold(Bench &b, const std::string &out) {
  std::ofstream o(out + "/hold.jsonl");
  struct Case {
    const char *name;
    bool adhesion;
    double ltm_hz;
    double flexor_hz;
  };
  // ltm_10hz_adhesion_off: the same muscle drive without attachment, the control of ltm_10hz.
  // tone: 10 Hz in the claw flexor (LTM) and the leg adductor MNs (Bench::flexor_hz), a test
  // stimulus for a fly with postural tone; tone_adhesion_off its control.
  const Case cases[] = {{"adhesion_off", false, 0.0, 0.0},       {"passive", true, 0.0, 0.0},
                        {"ltm_10hz", true, 10.0, 0.0},           {"ltm_10hz_adhesion_off", false, 10.0, 0.0},
                        {"tone", true, 10.0, 10.0},              {"tone_adhesion_off", false, 10.0, 10.0}};
  for (int s = 0; s < 2; ++s)
    for (const Pose &p : poses())
      for (const Case &c : cases) {
        const std::string dir = out + "/" + sex(s) + "_" + p.name + "_" + c.name;
        if (!diag_only(std::string(sex(s)) + "_" + p.name + "_" + c.name))
          continue;
        b.reset(s, p, c.adhesion);
        mkdir(dir.c_str(), 0755);
        Trace trace(b, dir + "/physics_trace.jsonl", std::string(sex(s)) + " " + p.name + " " + c.name, 16);
        // Anything but the pose's surface touched, from the set-down on (real ms from the end of
        // the tilt; negative: during the set-down or the tilt).
        bool other = false;
        double other_ms = 0.0;
        std::string other_geom;
        // (the tilt's own duration: up to 23 Dec 2026 this took 70 ms whatever FOOT_TEST_TILT_MS, so
        // the other_surface_ms of the 2000 ms rounds 11-12 count from 1930 ms before the tilt's end)
        const double tilt_end_ms = (140.0 + (p.name == "floor" ? 0.0 : Bench::tilt_real_ms())) * time_stretch();
        const auto watch_other = [&] {
          if (other)
            return;
          const int g = b.off_surface_geom(p.name);
          if (g >= 0) {
            other = true;
            other_ms = (b.w.now_ms - tilt_end_ms) / time_stretch();
            const char *gn = mj_id2name(b.w.m, mjOBJ_GEOM, g);
            other_geom = gn ? gn : std::to_string(g);
          }
        };
        // FOOT_DIAG_FEETLOG (diagnostics only): each foot's state every 1 ms of fly time: as well
        // as the foot's own readings, the law's two limits (lim_area_bw c x 6.6 bw, lim_shear_bw
        // c x 0.087 bw + 0.47 x S held; F is the smaller), the pull off the surface (pull_bw =
        // -load: positive, the leg pulls the pad off; F must exceed it) and the pad's height
        // above the thorax against gravity (up_mm, real mm: > 0 uphill)
        std::ofstream flog;
        if (std::getenv("FOOT_DIAG_FEETLOG"))
          flog.open(dir + "/feet_log.jsonl");
        // FOOT_DIAG_JOINTLOG (diagnostics only): the posture drive's leg DOFs every 1 ms of fly
        // time, as fractions of each DOF's torque clamp: err_deg target - q; ask, the drive's PD
        // torque; got, the muscles' torque applied; cap_pos / cap_neg, every drive MN at full
        // excitation each way at the current angles (no force-length or -velocity); use_pos /
        // use_neg, the part of that capacity the fit's excitations use; full_pos / full_neg,
        // the drive MNs at e > 0.99 over those pulling that way; con, the constraint (contact,
        // limit) torque on the DOF; bias, gravity and velocity terms (qfrc_bias); pas, the
        // joint's passive spring and damper
        std::ofstream jlog;
        if (std::getenv("FOOT_DIAG_JOINTLOG")) {
          jlog.open(dir + "/joints_log.jsonl");
          jlog << "{\"dofs\":[";
          for (std::size_t r = 0; r < b.posture_dofs.size(); ++r)
            jlog << (r ? "," : "") << "\"" << kDofs[b.posture_dofs[r]].motor << "\"";
          jlog << "],\"cf\":\"" << b.cf << "\"}\n";
          jlog.precision(4);
        }
        double next_log = 0.0, next_jlog = 0.0;
        const auto log_joints = [&] {
          if (!jlog.is_open() || b.w.now_ms / time_stretch() < next_jlog || b.posture_dofs.empty())
            return;
          next_jlog += 1.0;
          const Fly &f = b.fly();
          const auto &body = nm_webots::fly::motor_body(f.male);
          const std::size_t nd = b.posture_dofs.size(), nm = b.posture_mns.size();
          const bool g_ok = b.posture_G.size() == nd * nm;
          std::array<std::vector<double>, 12> col;
          for (auto &c2 : col)
            c2.assign(nd, 0.0);
          for (std::size_t r = 0; r < nd; ++r) {
            const int i = b.posture_dofs[r];
            const double mx = body.dofs[i].max_torque_model;
            const int qa = f.qadr[static_cast<std::size_t>(i)], da = f.dadr[static_cast<std::size_t>(i)];
            const double q = b.w.d->qpos[qa], qd = b.w.d->qvel[da];
            const double kp = mx / Bench::kPostureSatRad;
            const double tgt = b.posture_target[static_cast<std::size_t>(i)];
            double cp = 0.0, cn = 0.0, up = 0.0, un = 0.0;
            int np = 0, nn = 0, fp = 0, fn = 0;
            if (g_ok)
              for (std::size_t c2 = 0; c2 < nm; ++c2) {
                const double gx = b.posture_G[r * nm + c2], e = b.posture_e[c2];
                if (gx > 0.0) {
                  cp += gx, up += e * gx, ++np, fp += e > 0.99;
                } else if (gx < 0.0) {
                  cn += gx, un += e * gx, ++nn, fn += e > 0.99;
                }
              }
            col[0][r] = (tgt - q) * 180.0 / M_PI;
            col[1][r] = (kp * (tgt - q) - kp * Bench::kPostureDampMs * 1e-3 * qd) / mx;
            col[2][r] = f.torque[static_cast<std::size_t>(i)] / mx;
            col[3][r] = cp / mx;
            col[4][r] = cn / mx;
            col[5][r] = cp > 0.0 ? up / cp : 0.0;
            col[6][r] = cn < 0.0 ? un / cn : 0.0;
            col[7][r] = np ? static_cast<double>(fp) / np : 0.0;
            col[8][r] = nn ? static_cast<double>(fn) / nn : 0.0;
            col[9][r] = b.w.d->qfrc_constraint[da] / mx;
            col[10][r] = b.w.d->qfrc_bias[da] / mx;
            col[11][r] = b.w.d->qfrc_passive[da] / mx;
          }
          static const char *keys[12] = {"err_deg", "ask", "got", "cap_pos", "cap_neg", "use_pos",
                                         "use_neg", "full_pos", "full_neg", "con", "bias", "pas"};
          jlog << "{\"t_ms\":" << (b.w.now_ms - tilt_end_ms) / time_stretch();
          for (int k = 0; k < 12; ++k) {
            jlog << ",\"" << keys[k] << "\":[";
            for (std::size_t r = 0; r < nd; ++r)
              jlog << (r ? "," : "") << col[static_cast<std::size_t>(k)][r];
            jlog << "]";
          }
          jlog << "}\n";
        };
        const auto log_feet = [&] {
          log_joints();
          if (!flog.is_open() || b.w.now_ms / time_stretch() < next_log)
            return;
          next_log += 1.0;
          const V th = b.thorax();
          const auto on = b.pads_on_surface(p.name);
          const double gn = norm(V{b.w.m->opt.gravity[0], b.w.m->opt.gravity[1], b.w.m->opt.gravity[2]});
          const V upv = V{b.w.m->opt.gravity[0], b.w.m->opt.gravity[1], b.w.m->opt.gravity[2]} * (-1.0 / gn);
          const double full_bw = nm_fly_feet::kFootFullBw;
          const auto &fc = b.fly().feet.config();
          flog << "{\"t_ms\":" << (b.w.now_ms - tilt_end_ms) / time_stretch() << ",\"g\":[" << b.w.m->opt.gravity[0] / 9.81
               << "," << b.w.m->opt.gravity[1] / 9.81 << "," << b.w.m->opt.gravity[2] / 9.81 << "],\"thorax_mm\":["
               << th[0] / kBodyScale * 1e3 << "," << th[1] / kBodyScale * 1e3 << "," << th[2] / kBodyScale * 1e3
               << "],\"other\":\"" << other_geom << "\",\"feet\":[";
          auto &ft = b.fly().feet.feet();
          for (std::size_t i = 0; i < ft.size(); ++i) {
            const auto &f = ft[i];
            const V pad = b.pad_at(static_cast<int>(i));
            const double up_mm = dot(pad + th * -1.0, upv) / kBodyScale * 1e3;
            const double lim_area = f.contact * full_bw;
            const double lim_shear = f.contact * fc.shear_free_bw + fc.shear_slope * f.shear_held / b.weight;
            // the surface's whole tangential force on the pad (tan_bw) and its part against gravity
            // (tan_up_bw: > 0, the surface holds the pad up), to tell sliding from peeling; the
            // pad's centre (pad_mm, real mm, world)
            V tan{0, 0, 0};
            for (int c = 0; c < b.w.d->ncon; ++c) {
              const mjContact &con = b.w.d->contact[c];
              if (con.efc_address < 0 || (con.geom[0] != f.geom && con.geom[1] != f.geom))
                continue;
              mjtNum cf6[6];
              mj_contactForce(b.w.m, b.w.d, c, cf6);
              const double sgn = con.geom[0] == f.geom ? -1.0 : 1.0;
              for (int k = 0; k < 3; ++k)
                tan[static_cast<std::size_t>(k)] += sgn * (cf6[1] * con.frame[3 + k] + cf6[2] * con.frame[6 + k]);
            }
            const double tan_bw = norm(tan) / b.weight, tan_up_bw = dot(tan, upv) / b.weight;  // > 0: holds it up
            char row[640];
            std::snprintf(row, sizeof row,
                          "%s{\"on\":%d,\"touch\":%d,\"contact\":%.3g,\"flex\":%.3g,\"claw\":%.3g,\"shear_bw\":%.4g,"
                          "\"shear_held_bw\":%.4g,\"force_bw\":%.4g,\"applied_bw\":%.4g,\"load_bw\":%.4g,"
                          "\"pull_bw\":%.4g,\"lim_area_bw\":%.4g,\"lim_shear_bw\":%.4g,\"up_mm\":%.4g,"
                          "\"tan_bw\":%.4g,\"tan_up_bw\":%.4g,\"pad_mm\":[%.5g,%.5g,%.5g]}",
                          i ? "," : "", static_cast<int>(on[i]), static_cast<int>(f.touching), f.contact, f.flex, f.claw,
                          f.shear / b.weight, f.shear_held / b.weight, f.force / b.weight, f.applied / b.weight,
                          f.load / b.weight, -f.load / b.weight, lim_area, lim_shear, up_mm, tan_bw, tan_up_bw,
                          pad[0] / kBodyScale * 1e3, pad[1] / kBodyScale * 1e3, pad[2] / kBodyScale * 1e3);
            flog << row;
          }
          flog << "]}\n";
        };
        const auto each = [&] {
          trace(b);
          watch_other();
          log_feet();
        };
        b.ltm_hz = c.ltm_hz;
        b.flexor_hz = c.flexor_hz;
        if (const char *th = std::getenv("FOOT_DIAG_TONE_HZ"); th && c.flexor_hz > 0.0)  // diagnostic only
          b.ltm_hz = b.flexor_hz = std::atof(th);
        b.posture_setup();  // after the case's rates: a case with tone keeps its adductor MNs
        if (c.flexor_hz > 0.0 && p.name == "floor")
          std::printf("     %s tone: %zu leg MNs at %.0f Hz (%s), the claw flexor MNs at %.0f Hz\n", sex(s),
                      b.tone_mns().size(), b.flexor_hz,
                      std::getenv("FOOT_DIAG_TONE") ? std::getenv("FOOT_DIAG_TONE") : "adductor", b.ltm_hz);
        if (b.floor_gap_mm >= 0.0 && c.name == std::string("adhesion_off"))
          std::printf("     %s %s: set down %.2f mm over the floor, %.2f mm under the lid (legs and all)\n", sex(s),
                      p.name.c_str(), b.floor_gap_mm, b.lid_gap_mm);
        b.tilt(p, each);
        if (std::getenv("FOOT_DIAG_POSTURE_DUMP"))
          b.posture_dump((std::string(sex(s)) + " " + p.name + " " + c.name + " start of hold").c_str());
        const V p0 = b.thorax();
        const auto on0 = b.pads_on_surface(p.name);
        std::array<V, 6> at0{};
        for (int l = 0; l < 6; ++l)
          at0[static_cast<std::size_t>(l)] = b.pad_at(l);
        int pads0 = 0;
        for (bool x : on0)
          pads0 += x;
        double late_speed = 0.0;
        long late = 0;
        // the body (not the legs) bearing on anything during the hold: the largest normal
        // force on it and on the abdomen, body weights
        double body_max = 0.0, abdomen_max = 0.0;
        std::string body_geom;
        // per foot over the hold: the mean contact area c and held shear S (body weights)
        std::array<double, 6> c_sum{}, s_sum{};
        long n_feet = 0;
        // the abdomen's pitch on its hinge (degrees from its rest angle; negative = ventral, down
        // for a level fly): the late mean and the range over the hold
        int abd_dof = -1;
        for (int i = 0; i < kDofCount; ++i)
          if (std::string(kDofs[i].motor) == "abdomen_pitch")
            abd_dof = i;
        double abd_late = 0.0, abd_lo = 1e9, abd_hi = -1e9;
        const double t0 = b.w.now_ms;
        b.run(1000.0, [&] {
          each();
          const double abd_deg =
              abd_dof >= 0 ? b.w.d->qpos[b.fly().qadr[static_cast<std::size_t>(abd_dof)]] * 180.0 / M_PI : 0.0;
          abd_lo = std::min(abd_lo, abd_deg);
          abd_hi = std::max(abd_hi, abd_deg);
          {
            const auto &ff = b.fly().feet.feet();
            for (std::size_t l = 0; l < ff.size() && l < 6; ++l) {
              c_sum[l] += ff[l].contact;
              s_sum[l] += ff[l].shear_held / b.weight;
            }
            ++n_feet;
          }
          double abd = 0.0;
          std::string top;
          const double body = b.body_bearing_bw(&abd, &top);
          if (body > body_max) {
            body_max = body;
            body_geom = top;
          }
          abdomen_max = std::max(abdomen_max, abd);
          const double real = (b.w.now_ms - t0) / time_stretch();
          if (real > 700.0) {
            late_speed += b.speed() * b.speed();
            abd_late += abd_deg;
            ++late;
          }
        });
        abd_late /= static_cast<double>(std::max(1L, late));
        if (std::getenv("FOOT_DIAG_POSTURE_DUMP"))
          b.posture_dump((std::string(sex(s)) + " " + p.name + " " + c.name + " end of hold").c_str());
        // drift in fly units: mm and mm/s (model length / 8, speed / sqrt(8))
        const double drift = norm(b.thorax() + p0 * -1.0) / kBodyScale * 1e3;
        const double rms = std::sqrt(late_speed / std::max(1L, late)) / time_stretch() * 1e3;
        // The feet: how many pads are on the surface at the end, and how far the ones on it at
        // the start and at the end have slid (the legs are limp here, no brain: the body sags
        // on them, so the thorax's drift is reported, not judged).
        const auto on1 = b.pads_on_surface(p.name);
        int pads1 = 0;
        double slip = 0.0;
        for (int l = 0; l < 6; ++l) {
          const auto k = static_cast<std::size_t>(l);
          pads1 += on1[k];
          if (on0[k] && on1[k])
            slip = std::max(slip, norm(b.pad_at(l) + at0[k] * -1.0) / kBodyScale * 1e3);
        }
        // held: three or more pads still on the surface, none of them slid 0.1 mm (about a
        // pulvillus' length), nothing but that surface touched (no other support) and the
        // body (head, thorax, abdomen) bearing on nothing, that surface included
        const bool body_free = body_max <= kBodyBearingBw;
        const bool held = b.finite() && pads1 >= 3 && slip < 0.1 && !other && body_free;
        o << "{\"fly\":\"" << sex(s) << "\",\"pose\":\"" << p.name << "\",\"case\":\"" << c.name << "\",\"held\":"
          << (held ? "true" : "false") << ",\"pads_at_tilt\":" << pads0 << ",\"pads_end\":" << pads1
          << ",\"foot_slip_mm\":" << slip << ",\"other_surface_ms\":" << (other ? std::to_string(other_ms) : "null")
          << ",\"other_geom\":\"" << other_geom << "\",\"floor_gap_mm\":" << b.floor_gap_mm
          << ",\"lid_gap_mm\":" << b.lid_gap_mm << ",\"drift_mm\":" << drift
          << ",\"late_rms_mm_s\":" << rms << ",\"hold_bw\":" << b.hold() << ",\"body_bearing_max_bw\":" << body_max
          << ",\"abdomen_bearing_max_bw\":" << abdomen_max << ",\"body_bearing_geom\":\"" << body_geom
          << "\",\"abdomen_held\":" << (b.abdomen_held ? "true" : "false")
          << ",\"abdomen_k_scale\":" << b.abdomen_k_scale << ",\"abdomen_c_scale\":" << b.abdomen_c_scale
          << ",\"abdomen_pitch_late_deg\":" << abd_late
          << ",\"abdomen_pitch_min_deg\":" << abd_lo << ",\"abdomen_pitch_max_deg\":" << abd_hi << ",\"posture\":"
          << (b.posture.empty() ? "null" : "\"" + b.posture + "\"") << ",\"posture_err_rms_rad\":" << b.posture_error().first
          << ",\"posture_err_max_rad\":" << b.posture_error().second << ",\"tilt_ms\":" << Bench::tilt_real_ms() << ",\"feet_hold_mean\":{\"c\":[" << [&] {
               std::string t;
               for (int l = 0; l < 6; ++l)
                 t += (l ? "," : "") + std::to_string(c_sum[static_cast<std::size_t>(l)] / std::max(1L, n_feet));
               return t;
             }() << "],\"S_bw\":[" << [&] {
               std::string t;
               for (int l = 0; l < 6; ++l)
                 t += (l ? "," : "") + std::to_string(s_sum[static_cast<std::size_t>(l)] / std::max(1L, n_feet));
               return t;
             }() << "]},\"feet\":" << feet_json(b.fly()) << "}\n";
        o.flush();
        const bool expect = c.adhesion || p.name == "floor";
        char what[520];
        const auto [perr_rms, perr_max] = b.posture_error();
        char pe[96] = "";
        if (!b.posture.empty())
          std::snprintf(pe, sizeof pe, ", posture error rms %.3f max %.3f rad", perr_rms, perr_max);
        std::snprintf(what, sizeof what,
                      ": %s (pads on %d -> %d, foot slip %.3f mm, body drift %.2f mm, rms %.2f mm/s, body bearing "
                      "max %.4f bw%s%s, abdomen %.4f bw%s%s%s%s)",
                      held ? "holds" : "falls", pads0, pads1, slip, drift, rms, body_max, body_geom.empty() ? "" : " on ",
                      body_geom.c_str(), abdomen_max, other ? ", touched " : "", other ? other_geom.c_str() : "",
                      other ? (" at " + std::to_string(static_cast<int>(std::lround(other_ms))) + " ms").c_str() : "", pe);
        // Findings, not passes: off the floor, a fly with no motor activity at all (passive) or
        // with its claw flexors only (ltm_10hz) gets almost no shear towards the body from its
        // limp legs, so shear-sensitive pads hold it weakly or not at all; a hanging insect
        // pre-tensions its legs (Labonte and Federle 2016). Their outcome is reported, not
        // tuned; the hold is judged on the fly with postural tone (tone).
        const std::string cn = c.name;
        if (p.name != "floor" && (cn == "passive" || cn == "ltm_10hz")) {
          std::printf("     finding: %s %s %s: %s, pads %d -> %d, the pads slid %.3f mm in 1 s, body drift %.2f mm, "
                      "late body speed %.2f mm/s, body bearing max %.4f bw, abdomen %.4f bw%s%s%s\n",
                      sex(s), p.name.c_str(), c.name, held ? "holds" : "does not hold", pads0, pads1, slip, drift, rms,
                      body_max, abdomen_max, other ? ", touched " : "", other ? other_geom.c_str() : "", pe);
          check(b.finite(), std::string(sex(s)) + " " + p.name + " " + c.name + ": finite");
          continue;
        }
        check(held == expect, std::string(sex(s)) + " " + p.name + " " + c.name + what);
        // the solver: a held fly is still at the end (no shaking)
        if (held && c.adhesion)
          check(rms < 1.0, std::string(sex(s)) + " " + p.name + " " + c.name + ": still at the end (rms " +
                               std::to_string(rms) + " mm/s)");
      }
}

// CAPABILITY TEST, TEST-ONLY (never in the closed loop, a video, a model or a shipped value):
// can these feet and leg muscles hold the fly on the walls and under the lid at all, when its
// leg MNs are driven towards measured ground reaction forces (Bench::cap_targets: Endlein and
// Federle 2015 on walls, the pad law's least inward pull x cap_shear_margin under the lid)? The
// drive acts only through MN spike rates (the posture drive's NNLS fit), the claw flexor MNs at
// ltm_hz (10 Hz, the hold tests' rate, and 100 Hz, full excitation). The fly is driven so from
// the set-down on, through the tilt (FOOT_TEST_TILT_MS) and the 1 s hold. "Held" is the hold
// test's: three or more pads on the surface, none slid 0.1 mm, nothing else touched and the
// body bearing on nothing. Reported per leg over the last 300 ms of the hold (or the 300 ms
// before the fly first touched another surface): the target and the achieved net surface
// force (normal, + pressing; along the surface), the pad's holding force against its pull, the
// fit's missing torque and how many of the leg's MNs were at full excitation, and the torque
// clamp. A failure names its limit: the pad law (a pad pulled off beyond its holding force),
// the muscles (the fit short with the MNs saturated) or the torque clamp. Findings, not passes.
// TEST-ONLY standing-height capability (task A, 23 Dec; never in the closed loop, a model, a
// shipped value or a video). On the floor, both sexes, adhesion on and the claw flexors at
// 10 Hz (as test_floor): can the posture drive, through the fly's own leg MNs and the current
// muscles, hold the thorax FOOT_TEST_CLEARANCE_MM (real mm, 1.0) above the floor with the
// coxae and the abdomen clear, in the clearance pose (Bench::design_clearance)? Two drives:
//   "pd"      the posture drive of the hold tests: a PD torque towards the pose, no load term,
//             so a joint under load gives until its error asks for the torque;
//   "pd_load" that PD torque plus the static torque for every pad on the floor to carry
//             W / n_pads (the capability rig's floor target).
// Set down in the pose, 1 s (real) to settle, 1 s measured. Reported: the thorax heights (root
// origin, whole-fly CoM, thorax cuticle bottom and top, as tip_audit.py), the pad loads, what
// else bears on the floor (by part), the lowest point of each part, and per driven DOF and
// direction the torque asked, the static torque needed, the fit's torque, the capacity, the
// MNs' saturation, the joint-limit torque and the verdict on any shortfall (Bench::dof_json).
// The check: the root origin within 10 % of the pose's own set-down height with no coxa or
// abdomen contact. The target is the root above the least-squares plane of the six pads; on a
// flat floor the lowest pad touches it, so the floor-referenced height the pose gives is the
// design's set-down height (root above the lowest pad, upright), not the target itself.
void test_stand_height(Bench &b, const std::string &out) {
  std::ofstream o(out + "/stand_height.jsonl");
  const std::string saved = b.posture;
  b.posture = "clearance";
  const Pose floor = poses()[0];
  const double target_mm = Bench::clearance_target_mm();
  const auto mm = [](double x) { return x / kBodyScale * 1e3; };
  for (int s = 0; s < 2; ++s) {
    bool design_written = false;
    for (const std::string mode : {"pd", "pd_load"}) {
      const std::string name = std::string(sex(s)) + "_" + mode;
      if (!diag_only(name))
        continue;
      b.reset(s, floor, true);
      if (!design_written) {
        o << "{\"fly\":\"" << sex(s) << "\",\"design\":" << b.clearance[static_cast<std::size_t>(s)].report << "}\n";
        design_written = true;
      }
      b.ltm_hz = 10.0;
      b.cap_pose = floor.name;
      b.cap_at = floor.at;
      b.cap_normal = floor.normal;
      b.cap_use = mode == "pd" ? Bench::CapUse::report : Bench::CapUse::add;
      b.posture_setup();
      const std::string dir = out + "/stand_" + name;
      mkdir(dir.c_str(), 0755);
      Trace trace(b, dir + "/physics_trace.jsonl", "stand_height " + name, 16);
      b.run(1000.0, [&] { trace(b); });
      const V up{0, 0, 1}, at{0, 0, 0};
      std::vector<std::vector<Bench::DofSnap>> snaps;
      double root = 0, com = 0, bottom = 0, top = 0, upz = 0, pads = 0, root_min = 1e9, root_max = -1e9, pitch = 0, roll = 0;
      std::array<double, 6> load{};
      std::map<std::string, double> low_min, bear_mean, bear_max;
      long n = 0;
      double next = b.w.now_ms / time_stretch();
      b.want_muscles = true;
      b.run(1000.0, [&] {
        trace(b);
        if (b.w.now_ms / time_stretch() < next)
          return;
        next += 1.0;
        ++n;
        Fly &f = b.fly();
        snaps.push_back(b.dof_snapshot());
        const double z = b.thorax()[2];
        root += z, root_min = std::min(root_min, z), root_max = std::max(root_max, z);
        com += b.w.d->subtree_com[3 * b.w.m->body_rootid[f.root] + 2];
        const auto [lo, hi] = b.thorax_span(up, at);
        bottom += lo, top += hi;
        upz += b.w.d->xmat[9 * f.root + 8];
        // nose-up pitch: the body x axis above the horizontal; roll: the body y axis (to the
        // fly's left) above it (left side up), deg
        pitch += std::asin(std::clamp(static_cast<double>(b.w.d->xmat[9 * f.root + 6]), -1.0, 1.0)) * 180.0 / M_PI;
        roll += std::asin(std::clamp(static_cast<double>(b.w.d->xmat[9 * f.root + 7]), -1.0, 1.0)) * 180.0 / M_PI;
        const auto on = b.pads_on_surface(floor.name);
        for (std::size_t l = 0; l < 6; ++l) {
          load[l] += f.feet.feet()[l].load / b.weight;
          pads += on[l];
        }
        for (const auto &[k, v] : b.part_lows(up, at)) {
          auto it = low_min.find(k);
          if (it == low_min.end() || v < it->second)
            low_min[k] = v;
        }
        // the floor's normal force on every part of the fly that is not a foot
        std::map<std::string, double> bear;
        const int rootb = b.w.m->body_rootid[f.root];
        for (int c = 0; c < b.w.d->ncon; ++c) {
          const mjContact &con = b.w.d->contact[c];
          if (con.efc_address < 0)
            continue;
          for (int side = 0; side < 2; ++side) {
            const int mine = con.geom[side], other = con.geom[1 - side];
            if (b.w.m->body_rootid[b.w.m->geom_bodyid[mine]] != rootb || !on_pose_surface(b.w.m, other, floor.name))
              continue;
            const char *gn = mj_id2name(b.w.m, mjOBJ_GEOM, mine);
            const std::string part = Bench::part_of(gn ? gn : "");
            if (part == "foot")
              continue;
            mjtNum f6[6];
            mj_contactForce(b.w.m, b.w.d, c, f6);
            bear[part] += std::max(0.0, static_cast<double>(f6[0])) / b.weight;
          }
        }
        for (const auto &[k, v] : bear) {
          bear_mean[k] += v;
          bear_max[k] = std::max(bear_max[k], v);
        }
      });
      b.want_muscles = false;
      const auto muscles = b.muscle_G;  // the last fit's, per driven DOF
      const double nn = std::max(1L, n);
      for (auto &[k, v] : bear_mean)
        v /= nn;
      const double root_mm = mm(root / nn);
      const auto any = [](const std::map<std::string, double> &m, const char *k) {
        const auto it = m.find(k);
        return it != m.end() ? it->second : 0.0;
      };
      const bool coxa_clear = any(bear_max, "coxa") == 0.0 && (!low_min.count("coxa") || low_min.at("coxa") > 0.0);
      const bool abd_clear = any(bear_max, "abdomen") == 0.0 && (!low_min.count("abdomen") || low_min.at("abdomen") > 0.0);
      std::string unproduced;
      o << "{\"fly\":\"" << sex(s) << "\",\"drive\":\"" << mode << "\",\"target_root_mm\":" << target_mm
        << ",\"window\":\"1 s after 1 s to settle, sampled every real ms\",\"root_mm\":" << root_mm
        << ",\"root_min_mm\":" << mm(root_min) << ",\"root_max_mm\":" << mm(root_max) << ",\"com_mm\":" << mm(com / nn)
        << ",\"thorax_bottom_mm\":" << mm(bottom / nn) << ",\"thorax_top_mm\":" << mm(top / nn) << ",\"up_z\":" << upz / nn
        << ",\"pitch_nose_up_deg\":" << pitch / nn << ",\"roll_left_up_deg\":" << roll / nn
        << ",\"pads_on_mean\":" << pads / nn << ",\"pad_load_bw\":[";
      for (std::size_t l = 0; l < 6; ++l)
        o << (l ? "," : "") << load[l] / nn;
      o << "],\"part_lowest_min_mm\":{";
      bool first = true;
      for (const auto &[k, v] : low_min) {
        o << (first ? "" : ",") << "\"" << k << "\":" << mm(v);
        first = false;
      }
      o << "},\"floor_bears_mean_bw\":{";
      first = true;
      for (const auto &[k, v] : bear_mean) {
        o << (first ? "" : ",") << "\"" << k << "\":" << v;
        first = false;
      }
      o << "},\"floor_bears_max_bw\":{";
      first = true;
      for (const auto &[k, v] : bear_max) {
        o << (first ? "" : ",") << "\"" << k << "\":" << v;
        first = false;
      }
      o << "},\"coxae_clear\":" << (coxa_clear ? "true" : "false") << ",\"abdomen_clear\":" << (abd_clear ? "true" : "false")
        << ",\"posture_spikes\":" << b.posture_spikes << ",\"dofs\":";
      b.dof_json(o, snaps, &unproduced);
      // per driven DOF, the muscles pulling each way at the end of the window (torque at full
      // excitation over the DOF's maximum torque), largest first
      o << ",\"unproduced\":" << unproduced << ",\"muscles\":{";
      {
        const auto &body = nm_webots::fly::motor_body(b.fly().male);
        for (std::size_t r = 0; r < b.posture_dofs.size() && r < muscles.size(); ++r) {
          const double mx = body.dofs[b.posture_dofs[r]].max_torque_model;
          std::vector<std::pair<double, std::string>> v;
          for (const auto &[k, g] : muscles[r])
            if (g != 0.0)
              v.push_back({g / mx, k});
          std::sort(v.begin(), v.end(), [](const auto &a, const auto &c) { return std::fabs(a.first) > std::fabs(c.first); });
          o << (r ? "," : "") << "\"" << kDofs[b.posture_dofs[r]].motor << "\":{\"pos\":[";
          bool f1 = true;
          for (const auto &[g, k] : v)
            if (g > 0.0) {
              o << (f1 ? "" : ",") << "[\"" << k << "\"," << g << "]";
              f1 = false;
            }
          o << "],\"neg\":[";
          f1 = true;
          for (const auto &[g, k] : v)
            if (g < 0.0) {
              o << (f1 ? "" : ",") << "[\"" << k << "\"," << g << "]";
              f1 = false;
            }
          o << "]}";
        }
      }
      o << "}}\n";
      o.flush();
      double pl = 0.0;
      for (double v : load)
        pl += v / nn;
      std::printf("     stand_height %s: root %.3f mm (%.3f..%.3f; target %.2f), CoM %.3f, thorax bottom %.3f top %.3f mm, "
                  "up_z %.3f (pitch %.1f deg nose-up), pads on %.2f, pad loads sum %.3f bw; coxa lowest %.3f mm bears %.3f bw, abdomen lowest "
                  "%.3f mm bears %.3f bw, head bears %.3f, thorax bears %.3f bw\n       torque shortfall: %s\n",
                  name.c_str(), root_mm, mm(root_min), mm(root_max), target_mm, mm(com / nn), mm(bottom / nn), mm(top / nn),
                  upz / nn, pitch / nn, pads / nn, pl, low_min.count("coxa") ? mm(low_min.at("coxa")) : -1.0, any(bear_mean, "coxa"),
                  low_min.count("abdomen") ? mm(low_min.at("abdomen")) : -1.0, any(bear_mean, "abdomen"),
                  any(bear_mean, "head"), any(bear_mean, "thorax"), unproduced.c_str());
      const double set_down_mm = mm(b.clearance[static_cast<std::size_t>(s)].stand);
      check(b.finite() && std::fabs(root_mm - set_down_mm) <= 0.1 * set_down_mm && coxa_clear && abd_clear,
            "stand_height " + name + ": thorax held at " + std::to_string(root_mm) + " mm (the pose sets down at " +
                std::to_string(set_down_mm) + " +- 10 %; target " + std::to_string(target_mm) +
                " above the pads' plane), coxae " + (coxa_clear ? "clear" : "touching") + ", abdomen " +
                (abd_clear ? "clear" : "touching"));
      b.cap_pose.clear();
      b.cap_use = Bench::CapUse::replace;
    }
  }
  b.posture = saved;
}

void test_capability(Bench &b, const std::string &out) {
  std::ofstream o(out + "/capability.jsonl");
  const std::string saved = b.posture;
  // FOOT_TEST_CAP_POSTURE: the pose the other legs keep and the fly is set down in,
  // "standing" (the default) or "clearance" (task B, 23 Dec)
  const char *cap_posture = std::getenv("FOOT_TEST_CAP_POSTURE");
  b.posture = cap_posture && *cap_posture ? cap_posture : "standing";
  if (b.posture != "standing" && b.posture != "clearance") {
    std::printf("FOOT_TEST_CAP_POSTURE: \"standing\" or \"clearance\"\n");
    b.posture = saved;
    return;
  }
  b.cap_use = Bench::CapUse::replace;
  const double ltms[] = {10.0, 100.0};
  for (int s = 0; s < 2; ++s)
    for (const Pose &p : poses()) {
      if (p.name == "floor")
        continue;
      for (const double ltm : ltms) {
        const std::string name = std::string(sex(s)) + "_" + p.name + "_ltm" + std::to_string(static_cast<int>(ltm));
        if (!diag_only(name))
          continue;
        b.reset(s, p, true);
        b.ltm_hz = ltm;
        b.cap_pose = p.name;
        b.cap_at = p.at;
        b.cap_normal = p.normal;
        b.posture_setup();
        const std::string dir = out + "/cap_" + name;
        mkdir(dir.c_str(), 0755);
        Trace trace(b, dir + "/physics_trace.jsonl", "capability " + name, 16);
        const double tilt_end_ms = (140.0 + Bench::tilt_real_ms()) * time_stretch();
        bool other = false;
        double other_ms = 0.0;
        std::string other_geom;
        // per leg, a rolling 300 ms window of the hold (real ms), frozen when another surface is touched
        struct Acc {
          double tn = 0, tt = 0, an = 0, at = 0, force = 0, pull = 0, res = 0, ask = 0, full = 0;
          long n = 0;
        };
        std::vector<std::array<Acc, 6>> ring;
        std::vector<std::vector<Bench::DofSnap>> dof_ring;  // the same window, per driven DOF
        const auto sample = [&] {
          dof_ring.push_back(b.dof_snapshot());
          if (dof_ring.size() > 300)
            dof_ring.erase(dof_ring.begin());
          std::array<Acc, 6> a{};
          Fly &f = b.fly();
          const auto &body = nm_webots::fly::motor_body(f.male);
          const auto &ft = f.feet.feet();
          for (int l = 0; l < 6; ++l) {
            const auto k = static_cast<std::size_t>(l);
            Acc &x = a[k];
            const V n = b.cap_normal;
            const V tg = b.cap_grf[k];
            x.tn = dot(tg, n) / b.weight;
            x.tt = norm(tg + n * -dot(tg, n)) / b.weight;
            // achieved: the contact's tangential force on the pad, the load along the normal
            V tan{0, 0, 0};
            for (int c = 0; c < b.w.d->ncon; ++c) {
              const mjContact &con = b.w.d->contact[c];
              if (con.efc_address < 0 || (con.geom[0] != ft[k].geom && con.geom[1] != ft[k].geom))
                continue;
              mjtNum cf6[6];
              mj_contactForce(b.w.m, b.w.d, c, cf6);
              const double sgn = con.geom[0] == ft[k].geom ? -1.0 : 1.0;
              for (int j = 0; j < 3; ++j)
                tan[static_cast<std::size_t>(j)] += sgn * (cf6[1] * con.frame[3 + j] + cf6[2] * con.frame[6 + j]);
            }
            x.an = ft[k].load / b.weight;
            x.at = norm(tan) / b.weight;
            x.force = ft[k].force / b.weight;
            x.pull = -ft[k].load / b.weight;
            double r2 = 0.0, t2 = 0.0;
            int full = 0, mns = 0;
            for (std::size_t r = 0; r < b.posture_dofs.size() && r < b.posture_res.size(); ++r) {
              const int i = b.posture_dofs[r];
              if (b.dof_leg(i) != l)
                continue;
              const double mx = body.dofs[i].max_torque_model;
              r2 += (b.posture_res[r] / mx) * (b.posture_res[r] / mx);
              t2 += (b.posture_tau[r] / mx) * (b.posture_tau[r] / mx);
            }
            const std::size_t nm = b.posture_mns.size();
            if (b.posture_G.size() == b.posture_dofs.size() * nm)
              for (std::size_t c = 0; c < nm; ++c) {
                bool mine = false;
                for (std::size_t r = 0; r < b.posture_dofs.size() && !mine; ++r)
                  mine = b.dof_leg(b.posture_dofs[r]) == l && b.posture_G[r * nm + c] != 0.0;
                if (!mine)
                  continue;
                ++mns;
                full += b.posture_e[c] > 0.99;
              }
            x.res = std::sqrt(r2);
            x.ask = std::sqrt(t2);
            x.full = mns ? static_cast<double>(full) / mns : 0.0;
            x.n = 1;
          }
          ring.push_back(a);
          const std::size_t keep = static_cast<std::size_t>(300.0 / 1.0);
          if (ring.size() > keep)
            ring.erase(ring.begin());
        };
        double next_sample = 0.0;
        const auto each = [&] {
          trace(b);
          if (!other) {
            const int g = b.off_surface_geom(p.name);
            if (g >= 0) {
              other = true;
              other_ms = (b.w.now_ms - tilt_end_ms) / time_stretch();
              const char *gn = mj_id2name(b.w.m, mjOBJ_GEOM, g);
              other_geom = gn ? gn : std::to_string(g);
            }
          }
          if (!other && b.w.now_ms / time_stretch() >= next_sample) {
            next_sample += 1.0;
            sample();
          }
        };
        const long clamp0 = static_cast<long>(b.fly().legs.clamped_steps());
        b.tilt(p, each);
        const auto on0 = b.pads_on_surface(p.name);
        std::array<V, 6> at0{};
        for (int l = 0; l < 6; ++l)
          at0[static_cast<std::size_t>(l)] = b.pad_at(l);
        double body_max = 0.0;
        std::string body_geom;
        b.run(1000.0, [&] {
          each();
          std::string top;
          const double bb = b.body_bearing_bw(nullptr, &top);
          if (bb > body_max) {
            body_max = bb;
            body_geom = top;
          }
        });
        const auto on1 = b.pads_on_surface(p.name);
        int pads0 = 0, pads1 = 0;
        double slip = 0.0;
        for (int l = 0; l < 6; ++l) {
          const auto k = static_cast<std::size_t>(l);
          pads0 += on0[k];
          pads1 += on1[k];
          if (on0[k] && on1[k])
            slip = std::max(slip, norm(b.pad_at(l) + at0[k] * -1.0) / kBodyScale * 1e3);
        }
        const bool held = b.finite() && pads1 >= 3 && slip < 0.1 && !other && body_max <= kBodyBearingBw;
        std::array<Acc, 6> m{};
        for (const auto &a : ring)
          for (std::size_t k = 0; k < 6; ++k) {
            m[k].tn += a[k].tn, m[k].tt += a[k].tt, m[k].an += a[k].an, m[k].at += a[k].at;
            m[k].force += a[k].force, m[k].pull += a[k].pull, m[k].res += a[k].res, m[k].ask += a[k].ask;
            m[k].full += a[k].full;
            ++m[k].n;
          }
        const long clamps = static_cast<long>(b.fly().legs.clamped_steps()) - clamp0;
        // the limit: the worst pad margin (holding force less pull, bw) and the worst fit
        double worst_margin = 1e9, worst_res = 0.0, worst_full = 0.0;
        int wm = -1, wr = -1;
        o << "{\"fly\":\"" << sex(s) << "\",\"pose\":\"" << p.name << "\",\"posture\":\"" << b.posture
          << "\",\"ltm_hz\":" << ltm << ",\"mode\":\""
          << b.cap_mode << "\",\"held\":" << (held ? "true" : "false") << ",\"pads_at_tilt\":" << pads0
          << ",\"pads_end\":" << pads1 << ",\"foot_slip_mm\":" << slip
          << ",\"other_surface_ms\":" << (other ? std::to_string(other_ms) : "null") << ",\"other_geom\":\""
          << other_geom << "\",\"body_bearing_max_bw\":" << body_max << ",\"body_bearing_geom\":\"" << body_geom
          << "\",\"clamped_steps\":" << clamps << ",\"tilt_ms\":" << Bench::tilt_real_ms()
          << ",\"window\":\"last 300 ms before the end or the first other-surface touch\",\"legs\":[";
        for (int l = 0; l < 6; ++l) {
          const auto k = static_cast<std::size_t>(l);
          const double nn = std::max(1L, m[k].n);
          const double margin = (m[k].force - m[k].pull) / nn;
          if (m[k].n && b.cap_stance[k] && margin < worst_margin) {
            worst_margin = margin;
            wm = l;
          }
          if (m[k].res / nn > worst_res) {
            worst_res = m[k].res / nn;
            worst_full = m[k].full / nn;
            wr = l;
          }
          o << (l ? "," : "") << "{\"leg\":\"" << nm_webots::fly::kLegPrefix[l] << "\",\"stance_end\":"
            << static_cast<int>(on1[k]) << ",\"above_com\":" << static_cast<int>(b.cap_above[k])
            << ",\"target_normal_bw\":" << m[k].tn / nn << ",\"target_shear_bw\":" << m[k].tt / nn
            << ",\"achieved_normal_bw\":" << m[k].an / nn << ",\"achieved_shear_bw\":" << m[k].at / nn
            << ",\"pad_force_bw\":" << m[k].force / nn << ",\"pad_pull_bw\":" << m[k].pull / nn
            << ",\"fit_missing\":" << m[k].res / nn << ",\"fit_asked\":" << m[k].ask / nn
            << ",\"mns_full\":" << m[k].full / nn << "}";
        }
        std::string unproduced;
        o << "],\"dofs\":";
        b.dof_json(o, dof_ring, &unproduced);
        o << ",\"unproduced\":" << unproduced << "}\n";
        o.flush();
        std::string limit = "none";
        if (!held) {
          if (wm >= 0 && worst_margin < 0.0)
            limit = std::string("pad law: ") + nm_webots::fly::kLegPrefix[wm] + " pulled beyond its holding force";
          else if (wr >= 0 && worst_full > 0.5)
            limit = std::string("muscles: ") + nm_webots::fly::kLegPrefix[wr] + " fit short with its MNs saturated";
          else if (clamps > 0)
            limit = "torque clamp";
          else
            limit = "not attributed (see capability.jsonl)";
        }
        std::printf("     capability %s (%s): %s, pads %d -> %d, slip %.3f mm%s%s, body bearing %.4f bw, worst pad "
                    "margin %.3f bw (%s), worst fit missing %.3f of max (%s, MNs full %.2f), clamps %ld; limit: %s\n",
                    name.c_str(), b.cap_mode.c_str(), held ? "HOLDS" : "falls", pads0, pads1, slip,
                    other ? ", touched " : "", other ? (other_geom + " at " + std::to_string(std::lround(other_ms)) + " ms").c_str() : "",
                    body_max, wm >= 0 ? worst_margin : 0.0, wm >= 0 ? nm_webots::fly::kLegPrefix[wm] : "-", worst_res,
                    wr >= 0 ? nm_webots::fly::kLegPrefix[wr] : "-", worst_full, clamps, limit.c_str());
        std::printf("       torque shortfall (posture %s): %s\n", b.posture.c_str(), unproduced.c_str());
        check(b.finite(), "capability " + name + ": finite");
        b.cap_pose.clear();
      }
    }
  b.posture = saved;
  b.cap_pose.clear();
}

// Pull-off forces on the acrylic lid without gravity: one foot along the normal and along
// the surface, and the whole body along the normal.
void test_pull(Bench &b, const std::string &out) {
  std::ofstream o(out + "/pull.jsonl");
  const Pose lid = poses()[4];
  for (int s = 0; s < 2; ++s)
    for (double hz : {0.0, 500.0}) {  // relaxed, and a tetanus of the claw flexor
      const char *state = hz > 0.0 ? "full claw flexion" : "relaxed";
      const auto settle = [&] {
        b.reset(s, lid, true);
        b.ltm_hz = hz;
        b.run(150.0);
        b.gravity({0, 0, 0});
        b.run(20.0);
      };
      const double full = b.w.m->actuator_gainprm[mjNGAIN * b.w.fly[s].feet.feet()[0].act] / body_weight_model_n(s == 1);
      // One foot at a time, pulled at an angle to the lid: straight off it (90 degrees), and
      // towards the body at 60 and 20 degrees (Labonte and Federle 2016 peeled single pads
      // at 90 to 10 degrees). The pull-off is the normal part of the pull when the foot comes
      // off (their 'adhesion', F sin(phi)). Shear-sensitive pads come off a steep pull with
      // little force and hold a shallow one up to their contact area's force (with the claw
      // flexor in tetanus, the literature value). Only a foot that is down after settling
      // is measured.
      const double angles[3] = {90.0, 60.0, 20.0};
      int down = 0, agree = 0, sensitive = 0;
      double best_hold = 0.0;
      std::string summary;
      for (int leg = 0; leg < 6; ++leg) {
        double off_n[3] = {-1.0, -1.0, -1.0}, hold_n[3] = {0.0, 0.0, 0.0};
        bool measured = true;
        for (int a = 0; a < 3; ++a) {
          settle();
          const auto &foot = b.fly().feet.feet()[static_cast<std::size_t>(leg)];
          measured = measured && foot.touching;
          const double phi = angles[a] * 3.14159265358979323846 / 180.0;
          const V prox{foot.prox[0], foot.prox[1], foot.prox[2]};
          const V dir = V{0, 0, -std::sin(phi)} + prox * std::cos(phi);
          // slowly, as against the leg's damping a fast pull overshoots: 1.5 x the force the
          // pad's contact area allows (at least 1 bw) in 300 ms
          const double cap = foot.contact * b.w.m->actuator_gainprm[mjNGAIN * foot.act] / std::sin(phi);
          const double rate = 1.5 * std::max(cap, b.weight) / 300.0 * b.w.m->opt.timestep * 1e3 / time_stretch();
          double pull = 0.0, off = -1.0, hold = foot.force;
          b.run(400.0, [&] {
            if (off >= 0.0)
              return;
            if (!foot.touching) {
              off = pull;
              pull = 0.0;
            } else {
              hold = foot.force;
              pull += rate;
            }
            b.pull_pad(foot, pull, dir);
          });
          off_n[a] = off >= 0.0 ? off * std::sin(phi) : -1.0;
          hold_n[a] = hold;
          o << "{\"fly\":\"" << sex(s) << "\",\"test\":\"foot_angle\",\"leg\":\"" << kLegPrefix[leg]
            << "\",\"angle_deg\":" << angles[a] << ",\"ltm\":\"" << state << "\",\"down\":"
            << (foot.touching || off >= 0.0 ? "true" : "false") << ",\"flex\":" << foot.flex
            << ",\"contact\":" << foot.contact << ",\"hold_bw\":" << hold / b.weight
            << ",\"pull_off_bw\":" << off / b.weight << ",\"adhesion_bw\":" << off_n[a] / b.weight << "}\n";
        }
        if (!measured)
          continue;
        ++down;
        // the holding force just before the foot came off is what pulled it off
        agree += off_n[0] > 0.0 && std::fabs(off_n[0] - hold_n[0]) < 0.25 * std::max(hold_n[0], 0.05 * b.weight);
        sensitive += off_n[2] > 0.0 && off_n[0] < 0.25 * off_n[2] && off_n[1] < 0.5 * off_n[2];
        best_hold = std::max(best_hold, off_n[2] / b.weight);
        char one[96];
        std::snprintf(one, sizeof one, " %s %.2f/%.2f/%.2f", kLegPrefix[leg], off_n[0] / b.weight, off_n[1] / b.weight,
                      off_n[2] / b.weight);
        summary += one;
      }
      check(down >= 3 && agree == down, std::string(sex(s)) + " foot pull-off straight off the lid equals the holding force, " +
                                            state + " (feet down " + std::to_string(down) + ")");
      check(down >= 3 && sensitive == down,
            std::string(sex(s)) + " feet hold a pull towards the body and let go of a steep one, " + state +
                " (adhesion bw at 90/60/20 degrees:" + summary + ")");
      if (hz > 0.0)
        check(best_hold > 0.8 * full && best_hold < 1.05 * full,
              std::string(sex(s)) + " full claw flexion, pulled towards the body, reaches the literature value per foot (" +
                  std::to_string(best_hold) + " of " + std::to_string(full) + " bw)");
      // whole body, along the normal, through the thorax
      settle();
      double pull = 0.0, off = -1.0, hold = b.hold();
      const double rate = 1.5 * std::max(hold * b.weight, b.weight) / 300.0 * b.w.m->opt.timestep * 1e3 / time_stretch();
      b.run(400.0, [&] {
        if (off < 0.0 && b.pads_on() == 0)
          off = pull;
        if (off < 0.0)
          pull += rate;
        b.w.d->xfrc_applied[6 * b.fly().root + 2] -= off < 0.0 ? pull : 0.0;
      });
      o << "{\"fly\":\"" << sex(s) << "\",\"test\":\"body_normal\",\"ltm\":\"" << state << "\",\"hold_bw\":" << hold
        << ",\"pull_off_bw\":" << off / b.weight << ",\"literature_bw\":39.7}\n";
      check(off > b.weight && off / b.weight < 45.0,
            std::string(sex(s)) + " whole body pull-off, " + state + ": " + std::to_string(off / b.weight) +
                " body weights (Bactrocera on glass 39.7, all pads evenly loaded)");
      o.flush();
    }
}

// Validation of the pad law against the whole-fly measurement it is scaled from (Rebora et
// al. 2020, Insects 11:189, PMID 32192070, doi:10.3390/insects11030189, methods 2.6, results
// 3.3): Bactrocera oleae females on clean glass, wings fixed, a ~15 cm human hair waxed to
// the thorax and tied to a FORT-10 load cell (a force transducer, not a centrifuge); the
// substrate moved at 200 um/s perpendicular to it (pull-off) or parallel to it, opposite to
// the fly's pull (friction); the peak force over the fly's weight: pull-off 39.7 +- 2.0,
// friction 133.4 +- 9.7 (n = 15). Here: the fly standing on the chamber lid (smooth, pad=1
// claw=0) with gravity towards it, the claw flexors in tetanus (500 Hz, full LTM), the
// posture drive as FOOT_TEST_POSTURE says (the live fly grips actively; off: passive legs),
// and the hair a spring from an anchor that moves at 200 um/s real away from the surface or
// backwards along it, pulling the thorax (the measuring apparatus, as in test_pull; it never
// runs in the closed loop). The hair cannot push. Its stiffness is an estimate of the
// apparatus (FOOT_REBORA_K_N_M, real N/m, default 50: a 15 cm hair of ~60 um and E ~3 GPa);
// Froude similarity scales it by S^2. The run ends when no pad is on the glass or the
// anchor has travelled FOOT_REBORA_MM (real mm, default 0.8; the hair's force rings at a few
// hundred Hz, so a fall of the force alone ends nothing). Records the peak, the state of
// every foot at it, and the force and time at which the first pad let go.
void test_rebora(Bench &b, const std::string &out) {
  std::ofstream o(out + "/rebora.jsonl");
  const Pose glass = poses()[4];
  const char *ek = std::getenv("FOOT_REBORA_K_N_M");
  const char *em = std::getenv("FOOT_REBORA_MM");
  const double k = (ek ? std::atof(ek) : 50.0) * kBodyScale * kBodyScale;  // model N/m
  const double travel = (em ? std::atof(em) : 0.8) * 1e-3 * kBodyScale;    // model m
  const double v = 200e-6 * kBodyScale / time_stretch();                    // model m/s
  const char *only = std::getenv("FOOT_REBORA_ONLY");                        // <sex>_<dir>
  for (int s = 0; s < 2; ++s)
    for (const std::string dir_name : {"pull_off", "friction"}) {
      if (only && std::string(only) != std::string(sex(s)) + "_" + dir_name)
        continue;
      b.reset(s, glass, true);
      b.ltm_hz = 500.0;
      b.run(300.0);
      const V dir = dir_name == "pull_off" ? glass.normal : glass.ahead * -1.0;
      const V start = b.thorax();
      V anchor = start;
      const double dt = b.w.m->opt.timestep;
      double peak = 0.0, peak_ms = 0.0, moved_at_peak = 0.0, force = 0.0, hold_at_peak = 0.0;
      int pads_at_peak = 0, pads_min = 6;
      double first_off_ms = -1.0, first_off_bw = 0.0, max_hold = 0.0;
      std::array<double, 6> f_at{}, c_at{}, s_at{}, l_at{};
      std::string why = "travel";
      const double t0 = b.w.now_ms;
      bool done = false;
      const long n = std::lround(travel / v / dt);
      std::ofstream trace(out + "/rebora_" + sex(s) + "_" + dir_name + ".jsonl");
      for (long i = 0; i < n && !done; ++i) {
        b.step([&] {
          anchor = anchor + dir * (v * dt);
          const double stretch = dot(anchor + b.thorax() * -1.0, dir);
          force = k * std::max(0.0, stretch);
          mjtNum *x = b.w.d->xfrc_applied + 6 * b.fly().root;
          for (int c = 0; c < 3; ++c)
            x[c] += dir[static_cast<std::size_t>(c)] * force;
        });
        const int on = b.pads_on();
        pads_min = std::min(pads_min, on);
        max_hold = std::max(max_hold, b.hold());
        if (on < 6 && first_off_ms < 0.0) {
          first_off_ms = (b.w.now_ms - t0) / time_stretch();
          first_off_bw = force / b.weight;
        }
        if (force > peak) {
          peak = force;
          peak_ms = (b.w.now_ms - t0) / time_stretch();
          moved_at_peak = dot(b.thorax() + start * -1.0, dir) / kBodyScale * 1e3;
          pads_at_peak = on;
          hold_at_peak = b.hold();
          const auto &feet = b.fly().feet.feet();
          for (std::size_t j = 0; j < 6; ++j) {
            f_at[j] = feet[j].force / b.weight;
            c_at[j] = feet[j].contact;
            s_at[j] = feet[j].shear_held / b.weight;
            l_at[j] = feet[j].load / b.weight;
          }
        }
        if (i % std::max(1L, std::lround(1e-3 * time_stretch() / dt)) == 0)  // every 1 ms real
          trace << "{\"t_ms\":" << (b.w.now_ms - t0) / time_stretch() << ",\"force_bw\":" << force / b.weight
                << ",\"moved_mm\":" << dot(b.thorax() + start * -1.0, dir) / kBodyScale * 1e3
                << ",\"pads\":" << on << ",\"hold_bw\":" << b.hold() << "}\n";
        if (on == 0) {
          why = "no pad on the glass";
          done = true;
        } else if (!b.finite()) {
          why = "non-finite state";
          done = true;
        }
      }
      auto arr = [](const std::array<double, 6> &a) {
        std::string t = "[";
        for (std::size_t j = 0; j < 6; ++j)
          t += (j ? "," : "") + std::to_string(a[j]);
        return t + "]";
      };
      const char *posture_env = std::getenv("FOOT_TEST_POSTURE");
      o << "{\"fly\":\"" << sex(s) << "\",\"test\":\"" << dir_name << "\",\"posture\":\""
        << (posture_env ? posture_env : "none") << "\",\"ltm_hz\":500,\"k_real_n_m\":" << k / (kBodyScale * kBodyScale)
        << ",\"speed_real_um_s\":200,\"peak_bw\":" << peak / b.weight << ",\"literature_bw\":"
        << (dir_name == "pull_off" ? 39.7 : 133.4) << ",\"peak_real_ms\":" << peak_ms
        << ",\"moved_real_mm_at_peak\":" << moved_at_peak << ",\"pads_at_peak\":" << pads_at_peak
        << ",\"pads_min\":" << pads_min << ",\"hold_bw_at_peak\":" << hold_at_peak << ",\"max_hold_bw\":" << max_hold
        << ",\"first_pad_off_real_ms\":" << first_off_ms << ",\"force_bw_at_first_off\":" << first_off_bw << ",\"end\":\"" << why
        << "\",\"feet\":\"lf lm lh rf rm rh\",\"force_bw\":" << arr(f_at) << ",\"contact\":" << arr(c_at)
        << ",\"shear_held_bw\":" << arr(s_at) << ",\"load_bw\":" << arr(l_at);
      // steps on which a pad's friction took kTensileMuCap (pulled near its F: it holds less
      // shear than the law), per foot, and the cap in force (FOOT_DIAG_TENSILE_MU_CAP)
      std::array<double, 6> capped{};
      for (std::size_t j = 0; j < 6; ++j)
        capped[j] = static_cast<double>(b.fly().feet.feet()[j].capped);
      o << ",\"capped_steps\":" << arr(capped) << ",\"tensile_mu_cap\":" << b.w.foot_cfg.tensile_mu_cap << "}\n";
      o.flush();
      std::printf("%s %s (posture %s): peak %.3f bw (literature %.1f) at %.0f ms real, moved %.3f mm, pads %d; "
                  "first pad off at %.0f ms (%.3f bw); max summed F %.3f bw; end: %s\n",
                  sex(s), dir_name.c_str(), posture_env ? posture_env : "none", peak / b.weight,
                  dir_name == "pull_off" ? 39.7 : 133.4, peak_ms, moved_at_peak, pads_at_peak, first_off_ms,
                  first_off_bw, max_hold, why.c_str());
      std::fflush(stdout);
    }
}

// Can a leg lift its foot? The leg's own trochanter levation torque at its limit, on the
// oak table, with the foot relaxed, held by the claw flexor, and released by its relaxation.
void test_step(Bench &b, const std::string &out) {
  std::ofstream o(out + "/step.jsonl");
  Pose floor = poses()[0];
  for (int s = 0; s < 2; ++s)
    for (int leg = 0; leg < 6; ++leg) {
      const int dof = dof_index(std::string(kLegPrefix[leg]) + "_ctr_pitch");
      double lift_sign = 0.0;
      for (const char *mode : {"adhesion_off", "relaxed", "held", "released"}) {
        const std::string md = mode;
        double lifted = -1.0, height = 0.0;
        double best_height = 0.0;
        for (double sign : {1.0, -1.0}) {
          if (lift_sign != 0.0 && sign != lift_sign)
            continue;
          b.reset(s, floor, md != "adhesion_off");
          b.ltm_hz = md == "held" || md == "released" ? 500.0 : 0.0;
          b.run(150.0);
          if (md == "released")
            b.ltm_hz = 0.0;
          const auto &foot = b.fly().feet.feet()[static_cast<std::size_t>(leg)];
          const double t0 = b.w.now_ms;
          const double limit = motor_body(s == 1).dofs[dof].max_torque_model;
          const double z0 = b.w.d->geom_xpos[3 * foot.geom + 2];
          double off_ms = -1.0, top = 0.0;
          // Released from a full grip, the claw flexor relaxes (fly_muscles.hpp: a hold, then
          // its deactivation time constant) and the pads' contact area follows with the
          // attachment time; that foot gets 500 ms of its levation torque (the relaxed foot and
          // the foot without adhesion 200 ms).
          const double window = md == "released" ? 500.0 : 200.0;
          b.run(window, [&] {
            const double real = (b.w.now_ms - t0) / time_stretch();
            if (off_ms < 0.0 && !foot.touching)
              off_ms = real;
            top = std::max(top, b.w.d->geom_xpos[3 * foot.geom + 2] - z0);
            b.w.d->ctrl[b.fly().act[static_cast<std::size_t>(dof)]] = sign * limit;
          });
          if (top > best_height) {
            best_height = top;
            lifted = off_ms;
            height = top;
            if (md == "adhesion_off" && sign < 0.0)
              lift_sign = -1.0;
          }
        }
        if (md == "adhesion_off" && lift_sign == 0.0)
          lift_sign = 1.0;
        o << "{\"fly\":\"" << sex(s) << "\",\"leg\":\"" << kLegPrefix[leg] << "\",\"mode\":\"" << md
          << "\",\"foot_off_ms\":" << lifted << ",\"height_mm\":" << height / kBodyScale * 1e3 << "}\n";
        o.flush();
        if (md == "relaxed" || md == "released")
          check(lifted >= 0.0 && height / kBodyScale * 1e3 > 0.05,
                std::string(sex(s)) + " " + kLegPrefix[leg] + " lifts its foot, " + md + ": off after " +
                    std::to_string(lifted) + " ms, " + std::to_string(height / kBodyScale * 1e3) + " mm up");
        else
          std::printf("     %s %s %s: off after %.1f ms, %.3f mm up\n", sex(s), kLegPrefix[leg], mode, lifted,
                      height / kBodyScale * 1e3);
      }
    }
}

// Standing on the floor with and without adhesion: height, tilt, jitter, how deep the feet
// sink and the solver's accelerations.
void test_floor(Bench &b, const std::string &out) {
  std::ofstream o(out + "/floor.jsonl");
  const char *lz = std::getenv("FOOT_DIAG_FLOOR_LTM_HZ");  // diagnostic only
  const double ltm = lz ? std::atof(lz) : 10.0;
  for (int s = 0; s < 2; ++s) {
    double height[2] = {0, 0};
    // adhesion off and on, each limp and with the claw flexors driven (the matched control of
    // each: the tilt and the jitter are put down to the adhesion or to the drive)
    for (int k = 0; k < 4; ++k) {
      const int on = k % 2;
      const double hz = k < 2 ? 0.0 : ltm;
      b.reset(s, poses()[0], on == 1);
      b.ltm_hz = hz;
      // Set down with limp legs (no network), a fly whose feet hold the floor folds its legs
      // instead of splaying them and needs about 0.75 s to settle (0.15 s without adhesion):
      // stillness is measured after 1 s.
      b.run(1000.0);
      double v2 = 0.0, acc = 0.0, deepest = 0.0, zmin = 1e9, zmax = -1e9;
      long n = 0;
      b.run(500.0, [&] {
        v2 += b.speed() * b.speed();
        ++n;
        for (int i = 0; i < b.w.m->nv; ++i)
          acc = std::max(acc, std::fabs(b.w.d->qacc[i]));
        for (int c = 0; c < b.w.d->ncon; ++c)
          deepest = std::min(deepest, b.w.d->contact[c].dist);
        const double z = b.thorax()[2];
        zmin = std::min(zmin, z);
        zmax = std::max(zmax, z);
      });
      if (k < 2)
        height[on] = b.thorax()[2] / kBodyScale * 1e3;
      const double rms = std::sqrt(v2 / static_cast<double>(n)) / time_stretch() * 1e3;
      const double up = b.w.d->xmat[9 * b.fly().root + 8];
      o << "{\"fly\":\"" << sex(s) << "\",\"adhesion\":" << (on ? "true" : "false") << ",\"ltm_hz\":" << hz
        << ",\"thorax_mm\":" << b.thorax()[2] / kBodyScale * 1e3
        << ",\"stand_mm\":" << b.stand / kBodyScale * 1e3 << ",\"up_z\":" << up << ",\"rms_mm_s\":" << rms
        << ",\"thorax_z_range_mm\":" << (zmax - zmin) / kBodyScale * 1e3 << ",\"deepest_contact_mm\":"
        << deepest / kBodyScale * 1e3 << ",\"max_qacc\":" << acc << ",\"pads\":" << b.pads_on()
        << ",\"feet\":" << feet_json(b.fly()) << "}\n";
      // Upright means not toppled (body axis within 45 degrees of the vertical). The legs are
      // limp (no network), so the tilt is a posture, not a fall; the four cases put it down to
      // the adhesion or to the claw flexor drive. The solver's part is the stillness.
      const double tilt_deg = std::acos(std::clamp(up, -1.0, 1.0)) * 180.0 / 3.14159265358979323846;
      const int pads = b.pads_on();
      check(b.finite() && up > std::sqrt(0.5) && rms < 0.5 && pads == 6,
            std::string(sex(s)) + " stands still on the floor on all six feet, adhesion " + (on ? "on" : "off") +
                (hz > 0.0 ? ", claw flexors at " + std::to_string(static_cast<int>(hz)) + " Hz" : ", limp") +
                ": feet down " + std::to_string(pads) + ", rms " + std::to_string(rms) + " mm/s, tilt " +
                std::to_string(tilt_deg) + " deg (up " + std::to_string(up) + "), deepest contact " +
                std::to_string(deepest / kBodyScale * 1e3) + " mm");
    }
    check(std::fabs(height[1] - height[0]) < 0.1, std::string(sex(s)) + " adhesion leaves the limp stand height: " +
                                                      std::to_string(height[0]) + " -> " + std::to_string(height[1]) + " mm");
  }
}

// What the afferents report on the floor, the wall and the lid (rates in brain Hz over the
// last 0.35 s of fly time of a hold with 10 Hz in the LTM and leg adductor MNs).
void test_senses(Bench &b, const std::string &out) {
  std::ofstream o(out + "/senses.jsonl");
  for (int s = 0; s < 2; ++s) {
    std::map<std::string, std::map<std::string, double>> table;  // pose -> group -> Hz
    std::map<std::string, V> grav;
    for (const Pose &p : poses()) {
      b.reset(s, p, true);
      b.ltm_hz = 10.0;
      b.flexor_hz = 10.0;  // the hold's postural tone (test_hold "tone"), a test stimulus
      b.tilt(p);
      b.run(400.0);
      const auto c0 = b.fly().senses.counts();
      const double t0 = b.w.now_ms;
      b.run(350.0);
      const auto c1 = b.fly().senses.counts();
      const double sec = (b.w.now_ms - t0) * 1e-3;
      std::map<std::string, std::pair<double, int>> acc;
      const auto &ch = b.fly().senses.channels();
      for (std::size_t i = 0; i < ch.size(); ++i) {
        std::string g;
        const std::string sg = ch[i].sign > 0 ? "+" : "-";
        const std::string part = ch[i].leg >= 0 ? std::string(1, kLegPrefix[ch[i].leg][1]) : "";
        if (ch[i].organ == Organ::cs_joint)
          g = std::string("cs_") + kDofs[ch[i].dof].motor + sg;
        else if (ch[i].organ == Organ::cs_tarsus)
          g = "cs_tarsus_" + part;
        else if ((ch[i].organ == Organ::bristle_ra || ch[i].organ == Organ::bristle_sa) && ch[i].leg >= 0)
          g = std::string("touch_") + kLegPrefix[ch[i].leg];
        else if (ch[i].organ == Organ::jo)
          g = std::string("jo_") + static_cast<char>(ch[i].axis);
        else
          continue;
        acc[g].first += static_cast<double>(c1[i] - c0[i]) / sec;
        ++acc[g].second;
      }
      for (const auto &[g, v] : acc)
        table[p.name][g] = v.first / v.second;
      const auto &gh = b.fly().in.gravity_head;
      grav[p.name] = {gh[0], gh[1], gh[2]};
      o << "{\"fly\":\"" << sex(s) << "\",\"pose\":\"" << p.name << "\",\"gravity_head\":[" << gh[0] << "," << gh[1]
        << "," << gh[2] << "],\"pads\":" << b.pads_on() << ",\"feet\":" << feet_json(b.fly()) << ",\"hz\":{";
      bool first = true;
      for (const auto &[g, v] : table[p.name]) {
        o << (first ? "" : ",") << "\"" << g << "\":" << v;
        first = false;
      }
      o << "}}\n";
      o.flush();
      double touch = 0.0;
      for (const char *l : kLegPrefix)
        touch += table[p.name][std::string("touch_") + l];
      check(touch > 0.0, std::string(sex(s)) + " " + p.name + ": tarsal touch reports the surface (" +
                             std::to_string(touch / 6.0) + " Hz)");
    }
    check(grav["floor"][2] < -0.5 && grav["lid_inverted"][2] > 0.5 && std::fabs(grav["wall_head_up"][2]) < 0.6,
          std::string(sex(s)) + " gravity in the head frame follows the posture");
    // load on the trochanter: the dorsal (+) field reads the body pressing on the leg, the
    // ventral (-) one the body hanging from it
    double stand = 0.0, hang = 0.0;
    for (const char *l : kLegPrefix) {
      const std::string k = std::string("cs_") + l + "_ctr_pitch";
      stand += table["floor"][k + "+"] - table["floor"][k + "-"];
      hang += table["lid_inverted"][k + "+"] - table["lid_inverted"][k + "-"];
    }
    check(stand > hang, std::string(sex(s)) + " trochanteral campaniform balance (dorsal - ventral, sum of legs): " +
                            std::to_string(stand) + " Hz standing, " + std::to_string(hang) + " Hz hanging");
  }
}

// The pads' shear S under a prescribed pull (diagnostic, no check; round 10, 4a). A leg in
// tension pulls its foot along the leg towards the coxa, so S > 0 unless the leg stands at 90
// degrees to the surface. The fly is set down as in the hold test (140 ms, gravity pressing
// it on, the tone case's drive), then gravity is off and the thorax is pushed and pulled along
// the surface's normal: the force starts at FOOT_DIAG_SHEAR_PRESS_BW body weights into the
// surface (1, the weight it stood on, so the legs' compression is not released at once) and
// is ramped to FOOT_DIAG_SHEAR_PULL_BW away from it (1.5) over FOOT_DIAG_SHEAR_RAMP_MS real
// (500), then held 100 ms. With the press at 0 the legs' compression is released in one step
// (the first version, which pulled the pad-only feet off in 3-4 ms). The thorax is welded but
// for its rise: each step its rotation and its motion in the surface plane are set to zero.
// Every 2 ms real, per foot: touching, the attached fraction c, S, the S the law reads
// (shear_held), the load, the pad force and the leg's angle to the surface (coxa from the
// pad, degrees above the surface plane). FOOT_DIAG_ONLY: <sex>_<pose> (floor, wall_head_up,
// lid_inverted).
void test_shear_probe(Bench &b, const std::string &out) {
  std::ofstream o(out + "/shear_probe.jsonl");
  const char *e = std::getenv("FOOT_DIAG_SHEAR_PULL_BW");
  const double pull_bw = e ? std::atof(e) : 1.5;
  const char *ep = std::getenv("FOOT_DIAG_SHEAR_PRESS_BW");
  const double press_bw = ep ? std::atof(ep) : 1.0;
  const char *er = std::getenv("FOOT_DIAG_SHEAR_RAMP_MS");
  const double ramp_ms = er ? std::atof(er) : 500.0;
  for (int s = 0; s < 2; ++s)
    for (const Pose &p : poses()) {
      if (p.name != "floor" && p.name != "wall_head_up" && p.name != "lid_inverted")
        continue;
      if (!diag_only(std::string(sex(s)) + "_" + p.name))
        continue;
      b.reset(s, p, true);
      const char *et = std::getenv("FOOT_DIAG_SHEAR_TONE_HZ");
      b.ltm_hz = b.flexor_hz = et ? std::atof(et) : 10.0;
      // clearance of the body's colliders (head, thorax, abdomen) from the pose's surface,
      // real mm (< 0: in it), at the reset (the model's rest posture) and after the set-down
      const auto clearance = [&](const char *when) {
        std::string line;
        for (const char *part : {"head", "thorax", "abdomen"}) {
          // every collider of the part (the trunk collides through its cuticle hulls, one per
          // mesh: the abdomen has one per segment)
          const std::string bname = std::string(b.fly().prefix) + part;
          const int body = mj_name2id(b.w.m, mjOBJ_BODY, bname.c_str());
          double best = 1e9;
          for (int g = 0; body >= 0 && g < b.w.m->ngeom; ++g) {
            if (b.w.m->geom_bodyid[g] != body || (b.w.m->geom_contype[g] == 0 && b.w.m->geom_conaffinity[g] == 0))
              continue;
            for (int h = 0; h < b.w.m->ngeom; ++h)
              if (on_pose_surface(b.w.m, h, p.name))
                best = std::min(best, static_cast<double>(mj_geomDistance(b.w.m, b.w.d, g, h, 0.05, nullptr)));
          }
          char one[96];
          std::snprintf(one, sizeof one, " %s %.3f mm", part, best / kBodyScale * 1e3);
          line += one;
        }
        // the whole fly's centre of mass along the body axis against its pads (real mm, ahead
        // of the thorax), and the body's pitch (degrees, nose up > 0)
        const int root = b.fly().root;
        const V com = Bench::point(b.w.d->subtree_com + 3 * b.w.m->body_rootid[root]);
        const V th = b.thorax();
        const mjtNum *xm = b.w.d->xmat + 9 * root;
        const V ax{xm[0], xm[3], xm[6]};  // body x in the world
        const auto along = [&](const V &q) { return dot(q + th * -1.0, ax) / kBodyScale * 1e3; };
        std::string pads;
        for (const auto &f : b.fly().feet.feet()) {
          char one[24];
          std::snprintf(one, sizeof one, " %.2f", along(Bench::point(b.w.d->geom_xpos + 3 * f.geom)));
          pads += one;
        }
        const double pitch = std::asin(std::clamp(dot(ax, p.normal), -1.0, 1.0)) * 180.0 / M_PI;
        std::printf("     shear probe %s %s clearance %s (tone %g Hz):%s, thorax rise %.3f mm, pitch %.1f deg, "
                    "centre of mass %.2f mm along the body, pads (lf lm lh rf rm rh)%s mm\n",
                    sex(s), p.name.c_str(), when, b.ltm_hz, line.c_str(),
                    dot(b.thorax() + p.at * -1.0, p.normal) / kBodyScale * 1e3, pitch, along(com), pads.c_str());
      };
      mj_forward(b.w.m, b.w.d);
      clearance("at rest");
      b.run(140.0);
      clearance("after the set-down");
      b.gravity({0, 0, 0});
      const int qv = b.fly().free_qvel, root = b.fly().root;
      const V n = p.normal;
      const double hold_ms = 100.0, t0 = b.w.now_ms;
      double next = 0.0;
      // per foot at its last step on the surface: S, the S the law reads, the pull, the angle
      std::array<double, 6> s_end{}, held_end{}, pull_end{}, angle_end{}, held_max{};
      std::array<int, 6> pos_steps{}, neg_steps{}, on_steps{}, tension_steps{}, tension_pos{};
      b.run(ramp_ms + hold_ms, [&] {
        const double real = (b.w.now_ms - t0) / time_stretch();
        const double F = (-press_bw + (pull_bw + press_bw) * std::min(1.0, real / ramp_ms)) * b.weight;
        mjtNum *x = b.w.d->xfrc_applied + 6 * root;
        for (int k = 0; k < 3; ++k) {
          x[k] = F * n[static_cast<std::size_t>(k)];
          x[3 + k] = 0.0;
        }
        mjtNum *v = b.w.d->qvel + qv;
        const double vn = v[0] * n[0] + v[1] * n[1] + v[2] * n[2];
        for (int k = 0; k < 3; ++k) {
          v[k] = vn * n[static_cast<std::size_t>(k)];
          v[3 + k] = 0.0;
        }
        const auto &feet = b.fly().feet.feet();
        const bool log = real >= next;
        if (log) {
          next += 2.0;
          // what else of the fly bears on a surface: normal force of every contact of a fly
          // geom other than the six pads with anything not of the fly, by geom
          const int fly_root = b.w.m->body_rootid[b.fly().root];
          std::map<std::string, double> other;
          double other_n = 0.0, pads_n = 0.0;
          for (int c = 0; c < b.w.d->ncon; ++c) {
            const mjContact &con = b.w.d->contact[c];
            if (con.efc_address < 0)
              continue;
            int side = -1;
            for (int s2 = 0; s2 < 2; ++s2)
              if (b.w.m->body_rootid[b.w.m->geom_bodyid[con.geom[s2]]] == fly_root)
                side = s2;
            if (side < 0 || b.w.m->body_rootid[b.w.m->geom_bodyid[con.geom[1 - side]]] == fly_root)
              continue;
            mjtNum cf[6];
            mj_contactForce(b.w.m, b.w.d, c, cf);
            const bool pad = std::any_of(feet.begin(), feet.end(), [&](const auto &f) { return f.geom == con.geom[side]; });
            if (pad) {
              pads_n += cf[0];
              continue;
            }
            other_n += cf[0];
            const char *gn = mj_id2name(b.w.m, mjOBJ_GEOM, con.geom[side]);
            other[gn ? gn : std::to_string(con.geom[side])] += cf[0] / b.weight;
          }
          o << "{\"fly\":\"" << sex(s) << "\",\"pose\":\"" << p.name << "\",\"t_ms\":" << real
            << ",\"pull_bw\":" << F / b.weight << ",\"rise_mm\":"
            << dot(b.thorax(), n) / kBodyScale * 1e3 << ",\"pads_normal_bw\":" << pads_n / b.weight
            << ",\"other_normal_bw\":" << other_n / b.weight << ",\"other\":{";
          bool first = true;
          for (const auto &[g, v] : other) {
            o << (first ? "" : ",") << "\"" << g << "\":" << v;
            first = false;
          }
          o << "},\"feet\":[";
        }
        for (std::size_t i = 0; i < feet.size(); ++i) {
          const auto &f = feet[i];
          const V coxa = Bench::point(b.w.d->xpos + 3 * f.coxa), pad = Bench::point(b.w.d->geom_xpos + 3 * f.geom);
          const V to = coxa + pad * -1.0;
          const double angle = std::asin(std::clamp(dot(to, n) / std::max(norm(to), 1e-12), -1.0, 1.0)) * 180.0 / M_PI;
          if (f.touching) {
            ++on_steps[i];
            pos_steps[i] += f.shear > 0.0;
            neg_steps[i] += f.shear < 0.0;
            // the leg in tension: the surface pulls the pad (load below zero)
            if (f.load < 0.0) {
              ++tension_steps[i];
              tension_pos[i] += f.shear > 0.0;
            }
            s_end[i] = f.shear / b.weight;
            held_end[i] = f.shear_held / b.weight;
            held_max[i] = std::max(held_max[i], f.shear_held / b.weight);
            pull_end[i] = F / b.weight;
            angle_end[i] = angle;
          }
          if (log) {
            char row[320];
            std::snprintf(row, sizeof row,
                          "%s{\"on\":%d,\"c\":%.4g,\"S_bw\":%.5g,\"S_held_bw\":%.5g,\"load_bw\":%.5g,\"applied_bw\":%.5g,"
                          "\"force_bw\":%.5g,\"leg_angle_deg\":%.2f}",
                          i ? "," : "", static_cast<int>(f.touching), f.contact, f.shear / b.weight,
                          f.shear_held / b.weight, f.load / b.weight, f.applied / b.weight, f.force / b.weight, angle);
            o << row;
          }
        }
        if (log)
          o << "]}\n";
      });
      std::fill(b.w.d->xfrc_applied + 6 * root, b.w.d->xfrc_applied + 6 * root + 6, 0.0);
      std::string sum;
      for (int l = 0; l < 6; ++l) {
        const auto k = static_cast<std::size_t>(l);
        char one[256];
        std::snprintf(one, sizeof one,
                      " %s last on at pull %+.3f bw (%.0f deg): S %+.4f, held %.4f (max %.4f) bw; S>0 in %d/%d steps on"
                      " (S<0 %d), in %d/%d in tension;",
                      kLegPrefix[l], pull_end[k], angle_end[k], s_end[k], held_end[k], held_max[k], pos_steps[k],
                      on_steps[k], neg_steps[k], tension_pos[k], tension_steps[k]);
        sum += one;
      }
      std::printf("     shear probe %s %s, pressed %.2f then pulled to %.2f bw over %.0f ms:%s\n", sex(s),
                  p.name.c_str(), press_bw, pull_bw, ramp_ms, sum.c_str());
      o.flush();
    }
}

// Time series of one case, for finding out why a check fails (no check): every real ms the
// thorax, the body's up axis, the speed, and per foot touching, attached fraction, peel,
// holding force and load (body weights), LTM activation and the TiTa angle and torque.
// Spec "diag:<pose>:<adhesion 0|1>:<fly 0|1>:<ltm Hz>:<real ms after the tilt>".
void test_diag(Bench &b, const std::string &out, const std::string &spec) {
  std::vector<std::string> a;
  for (std::size_t i = 0, j; i <= spec.size(); i = j + 1) {
    j = spec.find(':', i);
    if (j == std::string::npos)
      j = spec.size();
    a.push_back(spec.substr(i, j - i));
  }
  if (a.size() != 6) {
    std::printf("bad diag spec %s\n", spec.c_str());
    ++failures;
    return;
  }
  const auto ps = poses();
  const auto it = std::find_if(ps.begin(), ps.end(), [&](const Pose &p) { return p.name == a[1]; });
  if (it == ps.end()) {
    std::printf("no pose %s\n", a[1].c_str());
    ++failures;
    return;
  }
  const int s = std::stoi(a[3]);
  b.reset(s, *it, a[2] == "1");
  b.ltm_hz = std::stod(a[4]);
  std::string name = spec;
  std::replace(name.begin(), name.end(), ':', '_');
  std::ofstream o(out + "/" + name + ".tsv");
  o << "t_ms\tphase\tx_mm\ty_mm\tz_mm\tup\tspeed_mm_s\tmax_qacc";
  for (const char *l : kLegPrefix)
    for (const char *k : {"touch", "att", "peel", "hold", "load", "flex", "tita", "tita_tau"})
      o << "\t" << l << "_" << k;
  o << "\n";
  int tita[6];
  for (int l = 0; l < 6; ++l)
    tita[l] = dof_index(std::string(kLegPrefix[l]) + "_tita");
  {
    // deepest contact of this fly's geoms with anything at the set-down
    double deepest = 0.0;
    const int root = b.w.m->body_rootid[b.fly().root];
    for (int c = 0; c < b.w.d->ncon; ++c) {
      const mjContact &con = b.w.d->contact[c];
      if (b.w.m->body_rootid[b.w.m->geom_bodyid[con.geom[0]]] == root ||
          b.w.m->body_rootid[b.w.m->geom_bodyid[con.geom[1]]] == root)
        deepest = std::min(deepest, con.dist);
    }
    std::printf("diag %s: deepest contact at the set-down %.4f mm, clearance %.3f mm\n", spec.c_str(),
                deepest / kBodyScale * 1e3, it->clear / kBodyScale * 1e3);
  }
  const V p0 = b.thorax();
  const double weight = b.weight;
  double last_ms = -1.0;
  std::string phase = "set_down";
  // Every contact of the fly, every step, for the first FOOT_DIAG_CONTACTS_MS real ms.
  const char *cms = std::getenv("FOOT_DIAG_CONTACTS_MS");
  const double contacts_ms = cms ? std::atof(cms) : 0.0;
  std::ofstream co;
  if (contacts_ms > 0.0) {
    co.open(out + "/" + name + ".contacts.tsv");
    co << "t_ms\tmine\tother\tdist_um\tin_solver\tnormal_bw\tnx\tny\tnz\n";
  }
  const auto contacts = [&] {
    const double real = b.w.now_ms / time_stretch();
    if (!co.is_open() || real > contacts_ms)
      return;
    const int root = b.w.m->body_rootid[b.fly().root];
    for (int c = 0; c < b.w.d->ncon; ++c) {
      const mjContact &con = b.w.d->contact[c];
      int side = -1;
      for (int s2 = 0; s2 < 2; ++s2)
        if (b.w.m->body_rootid[b.w.m->geom_bodyid[con.geom[s2]]] == root)
          side = s2;
      if (side < 0)
        continue;
      mjtNum f[6] = {0, 0, 0, 0, 0, 0};
      if (con.efc_address >= 0)
        mj_contactForce(b.w.m, b.w.d, c, f);
      const char *mn = mj_id2name(b.w.m, mjOBJ_GEOM, con.geom[side]);
      const char *on = mj_id2name(b.w.m, mjOBJ_GEOM, con.geom[1 - side]);
      co << real << "\t" << (mn ? mn : "?") << "\t" << (on ? on : "?") << "\t"
         << con.dist / kBodyScale * 1e6 << "\t" << (con.efc_address >= 0) << "\t" << f[0] / weight << "\t"
         << con.frame[0] << "\t" << con.frame[1] << "\t" << con.frame[2] << "\n";
    }
  };
  const auto row = [&] {
    contacts();
    const double real = b.w.now_ms / time_stretch();
    if (real - last_ms < 1.0 - 1e-9)
      return;
    last_ms = real;
    const V p = b.thorax() + p0 * -1.0;
    double acc = 0.0;
    for (int i = 0; i < b.w.m->nv; ++i)
      acc = std::max(acc, std::fabs(b.w.d->qacc[i]));
    o << real << "\t" << phase;
    for (double v : p)
      o << "\t" << v / kBodyScale * 1e3;
    o << "\t" << b.w.d->xmat[9 * b.fly().root + 8] << "\t" << b.speed() / time_stretch() * 1e3 << "\t" << acc;
    const Fly &f = b.fly();
    for (int l = 0; l < 6; ++l) {
      const auto &ft = f.feet.feet()[static_cast<std::size_t>(l)];
      o << "\t" << ft.touching << "\t" << ft.contact << "\t" << ft.peel << "\t" << ft.force / weight << "\t"
        << ft.load / weight << "\t" << ft.flex << "\t" << f.q[static_cast<std::size_t>(tita[l])] << "\t"
        << f.torque[static_cast<std::size_t>(tita[l])];
    }
    o << "\n";
  };
  b.tilt(*it, row);
  phase = "hold";
  b.run(std::stod(a[5]), row);
  const V d = b.thorax() + p0 * -1.0;
  std::printf("diag %s: drift %.3f mm, up %.3f, pads %d, hold %.2f bw, finite %d\n", spec.c_str(),
              norm(d) / kBodyScale * 1e3, b.w.d->xmat[9 * b.fly().root + 8], b.pads_on(), b.hold(), b.finite());
}

// A muscle-only stepping clip at the arena's time step and at half of it (a physics test,
// not behaviour: no network runs). Each leg's motor neurons get a synthetic alternating-tripod
// spike train (lf, rm, lh against rf, lm, rh; 8 Hz, 40 ms swings, real time): in swing the
// MNs of the coxa promotors and trochanter levators, in stance those of the remotors and
// depressors. An MN's role comes from its muscles' own action at neutral (kMuscles:
// coxa_tip_delta_mm[0] for the coxal muscles, ctr_interior_delta_rad for the trochanteral
// ones); tibial and tarsal muscles get no drive. The synthetic drive is a test driver only:
// nothing in the closed loop scripts stepping. Converged in the step: the same steps, the
// lift-off latency within 2 ms, the swing duration within 5 % and the joints' peak speeds
// within 10 % at half the step. A foot's contact counts as changed only after it has stayed
// changed for 2 ms of fly time (a swing lasts 40 ms).
// Each run writes walk_<fly>_<adhesion>_<step>.trace.jsonl (render_trace.py).
void test_walk(Bench &b, const std::string &out) {
  std::ofstream o(out + "/walk.jsonl");
  double period_ms = 125.0, swing_ms = 40.0, settle_ms = 150.0, clip_ms = 1000.0;
  double swing_hz = 150.0, stance_hz = 60.0;  // brain Hz (100 = full excitation)
  // diagnostics: "period swing clip" real ms, then swing and stance MN rates
  if (const char *e = std::getenv("FOOT_DIAG_WALK"))
    std::sscanf(e, "%lf %lf %lf %lf %lf", &period_ms, &swing_ms, &clip_ms, &swing_hz, &stance_hz);
  const bool tripod_a[6] = {true, false, true, false, true, false};  // lf lm lh rf rm rh
  const char *joints[] = {"thc_yaw", "thc_pitch", "thc_roll", "ctr_pitch", "ctr_roll", "fti", "tita", "tata"};
  constexpr int kJ = 8;
  for (int s = 0; s < 2; ++s) {
    // the MNs' roles on this fly's map: +1 swing, -1 stance, 0 no drive
    b.reset(s, poses()[0], true);
    const FlyMotorMap &map = b.fly().map;
    std::vector<int> role(map.outputs.size(), 0);
    int n_swing = 0, n_stance = 0;
    for (std::size_t i = 0; i < map.outputs.size(); ++i) {
      const MnSpec &spec = map.outputs[i];
      if (spec.effector != Effector::leg_muscle || spec.direct_dof >= 0 || spec.leg == Leg::count)
        continue;
      double pro = 0.0, lev = 0.0;
      for (std::size_t k = 0; k < spec.muscles.size(); ++k) {
        const MuscleGeometry &g = nm_webots::fly::muscle_geometry(spec.muscles[k], spec.leg);
        const double sh = k < spec.shares.size() ? spec.shares[k] : 1.0;
        const std::string name = g.name;
        if (name.rfind("LFC_", 0) == 0)
          pro += sh * g.coxa_tip_delta_mm[0];
        else if (name.rfind("LFF_", 0) == 0)
          lev += -sh * g.ctr_interior_delta_rad;
      }
      const double v = pro != 0.0 ? pro : lev;
      role[i] = v > 0.0 ? 1 : v < 0.0 ? -1 : 0;
      n_swing += role[i] > 0;
      n_stance += role[i] < 0;
    }
    std::printf("     %s: %d swing MNs (promotor, levator), %d stance MNs (remotor, depressor)\n", sex(s), n_swing,
                n_stance);
    int jdof[6][kJ];
    for (int l = 0; l < 6; ++l)
      for (int k = 0; k < kJ; ++k) {
        const std::string n = b.fly().prefix + kLegPrefix[l] + "_" + joints[k];
        const int j = mj_name2id(b.w.m, mjOBJ_JOINT, n.c_str());
        jdof[l][k] = j >= 0 ? b.w.m->jnt_dofadr[j] : -1;
      }
    for (int on = 1; on >= 0; --on) {
      struct Result {
        double lat_mean[6], lat_sd[6], swing_mean[6], swing_sd[6], peak[kJ];
        int steps[6];
        double thorax_dx_mm;
      } res[2];
      const double dt0 = b.w.m->opt.timestep;
      // 0: half the step (reference); 1: the arena's step (the model)
      for (int v = 0; v < 2; ++v) {
        b.w.m->opt.timestep = v == 0 ? 0.5 * dt0 : dt0;
        b.reset(s, poses()[0], on == 1);
        b.run(settle_ms);
        const double t0 = b.w.now_ms, x0 = b.thorax()[0];
        const std::string tag = std::string(sex(s)) + "_" + (on ? "adhesion" : "no_adhesion") + "_" +
                                (v == 0 ? "half_step" : "step");
        Trace tr(b, out + "/walk_" + tag + ".trace.jsonl", "muscle-only stepping clip, synthetic tripod drive: " + tag,
                 std::max(1L, std::lround(1000.0 / 60.0 * time_stretch() / (b.w.m->opt.timestep * 1e3))));
        std::vector<double> next(map.outputs.size(), 0.0);
        std::vector<double> lat[6], dur[6];
        bool was[6];
        double off_at[6], onset[6], pend[6];
        for (int l = 0; l < 6; ++l) {
          was[l] = b.fly().feet.feet()[static_cast<std::size_t>(l)].touching;
          off_at[l] = onset[l] = pend[l] = -1.0;
        }
        double peak[kJ] = {0, 0, 0, 0, 0, 0, 0, 0};
        b.run(clip_ms, [&] {
          const double real = (b.w.now_ms - t0) / time_stretch();
          bool swing[6];
          for (int l = 0; l < 6; ++l) {
            const double ph = std::fmod(real + (tripod_a[l] ? 0.0 : 0.5 * period_ms), period_ms);
            swing[l] = ph < swing_ms;
            if (swing[l] && ph < 1000.0 * b.w.m->opt.timestep / time_stretch() + 1e-9)
              onset[l] = real;
          }
          for (std::size_t i = 0; i < role.size(); ++i) {
            if (!role[i])
              continue;
            const int l = static_cast<int>(map.outputs[i].leg);
            const bool active = role[i] > 0 ? swing[l] : !swing[l];
            if (active && b.w.now_ms >= next[i]) {
              b.fly().rate_drive.spike(i, b.w.now_ms);
              next[i] = b.w.now_ms + 1000.0 / (role[i] > 0 ? swing_hz : stance_hz);
            }
          }
          for (int l = 0; l < 6; ++l) {
            // debounced: a change counts, at the time it began, once it has lasted 2 ms
            const bool raw = b.fly().feet.feet()[static_cast<std::size_t>(l)].touching;
            bool now = was[l];
            double at = real;
            if (raw == was[l]) {
              pend[l] = -1.0;
            } else {
              if (pend[l] < 0.0)
                pend[l] = real;
              if (real - pend[l] >= 2.0) {
                now = raw;
                at = pend[l];
                pend[l] = -1.0;
              }
            }
            if (was[l] && !now) {
              off_at[l] = at;
              if (onset[l] >= 0.0 && at - onset[l] < period_ms && at > 2.0 * period_ms)
                lat[l].push_back(at - onset[l]);
            }
            if (!was[l] && now && off_at[l] >= 0.0 && at > 2.0 * period_ms) {
              dur[l].push_back(at - off_at[l]);
              off_at[l] = -1.0;
            }
            was[l] = now;
            if (real > 2.0 * period_ms)
              for (int k = 0; k < kJ; ++k)
                if (jdof[l][k] >= 0)
                  peak[k] = std::max(peak[k], std::fabs(b.w.d->qvel[jdof[l][k]]) * time_stretch());
          }
          tr(b);
        });
        Result &r = res[v];
        const auto stats = [](const std::vector<double> &v, double &mean, double &sd) {
          mean = sd = 0.0;
          if (v.empty())
            return;
          for (double x : v)
            mean += x;
          mean /= static_cast<double>(v.size());
          for (double x : v)
            sd += (x - mean) * (x - mean);
          sd = std::sqrt(sd / static_cast<double>(v.size()));
        };
        for (int l = 0; l < 6; ++l) {
          stats(lat[l], r.lat_mean[l], r.lat_sd[l]);
          stats(dur[l], r.swing_mean[l], r.swing_sd[l]);
          r.steps[l] = static_cast<int>(lat[l].size());
        }
        std::copy(peak, peak + kJ, r.peak);
        r.thorax_dx_mm = (b.thorax()[0] - x0) / kBodyScale * 1e3;
        o << "{\"fly\":\"" << sex(s) << "\",\"adhesion\":" << (on ? "true" : "false") << ",\"timestep_ms\":" << b.w.m->opt.timestep * 1e3 << ",\"finite\":" << (b.finite() ? "true" : "false") << ",\"thorax_dx_mm\":" << r.thorax_dx_mm << ",\"legs\":{";
        for (int l = 0; l < 6; ++l)
          o << (l ? "," : "") << "\"" << kLegPrefix[l] << "\":{\"steps\":" << r.steps[l] << ",\"liftoff_ms\":["
            << r.lat_mean[l] << "," << r.lat_sd[l] << "],\"swing_ms\":[" << r.swing_mean[l] << "," << r.swing_sd[l]
            << "]}";
        o << "},\"peak_joint_rad_s\":{";
        for (int k = 0; k < kJ; ++k)
          o << (k ? "," : "") << "\"" << joints[k] << "\":" << r.peak[k];
        o << "}}\n";
        o.flush();
      }
      b.w.m->opt.timestep = dt0;
      // the step against half of it: the same steps, timing within 2 ms or 5 %, peaks within 10 %
      const Result &a = res[1], &z = res[0];
      int steps_a = 0, steps_z = 0;
      double worst_lat = 0.0, worst_swing = 0.0, worst_peak = 0.0;
      std::string detail;
      for (int l = 0; l < 6; ++l) {
        steps_a += a.steps[l];
        steps_z += z.steps[l];
        worst_lat = std::max(worst_lat, std::fabs(a.lat_mean[l] - z.lat_mean[l]));
        if (z.swing_mean[l] > 0.0)
          worst_swing = std::max(worst_swing, std::fabs(a.swing_mean[l] / z.swing_mean[l] - 1.0));
      }
      for (int k = 0; k < kJ; ++k) {
        char one[96];
        std::snprintf(one, sizeof one, " %s %.1f/%.1f", joints[k], a.peak[k], z.peak[k]);
        detail += one;
        if (z.peak[k] > 0.0)
          worst_peak = std::max(worst_peak, std::fabs(a.peak[k] / z.peak[k] - 1.0));
      }
      const std::string what = std::string(sex(s)) + " stepping, adhesion " + (on ? "on" : "off") +
                               ", the step against half of it: steps " + std::to_string(steps_a) + "/" +
                               std::to_string(steps_z) + ", lift-off latency within " +
                               std::to_string(worst_lat) + " ms, swing duration within " +
                               std::to_string(100.0 * worst_swing) + " %, peak joint speeds within " +
                               std::to_string(100.0 * worst_peak) + " % (rad/s real, step/half step:" + detail + ")";
      check(steps_a > 0 && std::abs(steps_a - steps_z) <= 1 && worst_lat <= 2.0 && worst_swing <= 0.05 &&
                worst_peak <= 0.10,
            what);
    }
  }
}


// The shear T at which a pad slips: T = k F(T), with F = min(c full, c free + slope S) and
// S = T cos(theta) its shear towards the body; k is the shear held per newton of F.
double slip_shear(double k, double cos_t, double cfree, double cfull, double slope) {
  const double g = k * slope * std::max(0.0, cos_t);
  if (g < 1.0) {
    const double t = k * cfree / (1.0 - g);
    if (cfree + slope * t * std::max(0.0, cos_t) <= cfull)
      return t;
  }
  return k * cfull;  // the adhesion saturates first (or runs away to it)
}

// One sex's pad, without its fly, in a model of six of them: the arena's pad sphere, its
// contact parameters and adhesion gain, the pretarsus's mass, sliding on three axes (no
// rolling) over blocks with the lid's contact parameters and grip. A "coxa" body sets the
// direction towards the body.
std::string unit_pad_model(const mjModel *am, int pad, int act, double mass, int surf, const nm_fly_feet::Grip &grip) {
  std::ostringstream x;
  x.precision(12);
  const auto v = [](const mjtNum *p, int n) {
    std::ostringstream s;
    s.precision(12);
    for (int i = 0; i < n; ++i)
      s << (i ? " " : "") << p[i];
    return s.str();
  };
  const auto contact = [&](int g) {
    std::ostringstream s;
    s.precision(12);
    s << " condim=\"" << am->geom_condim[g] << "\" priority=\"" << am->geom_priority[g] << "\" friction=\""
      << v(am->geom_friction + 3 * g, 3) << "\" solref=\"" << v(am->geom_solref + mjNREF * g, mjNREF)
      << "\" solimp=\"" << v(am->geom_solimp + mjNIMP * g, mjNIMP) << "\" solmix=\"" << am->geom_solmix[g]
      << "\" margin=\"" << am->geom_margin[g] << "\" gap=\"" << am->geom_gap[g] << "\"";
    return s.str();
  };
  const double r = am->geom_size[3 * pad], inertia = std::max(0.4 * mass * r * r, 1e-14);
  x << "<mujoco model=\"pad_tension_unit\">\n  <option timestep=\"" << am->opt.timestep << "\" cone=\""
    << (am->opt.cone == mjCONE_PYRAMIDAL ? "pyramidal" : "elliptic") << "\" noslip_iterations=\""
    << am->opt.noslip_iterations << "\" noslip_tolerance=\"" << am->opt.noslip_tolerance << "\" tolerance=\""
    << am->opt.tolerance << "\" impratio=\"" << am->opt.impratio << "\" gravity=\"0 0 0\"/>\n  <worldbody>\n";
  for (int k = 0; k < 6; ++k) {
    const std::string p = std::string("u_") + nm_webots::fly::kLegPrefix[k];
    const double cx = 0.05 * k;
    x << "    <geom name=\"surf_" << k << "\" type=\"box\" size=\"0.02 0.02 0.002\" pos=\"" << cx
      << " 0 -0.002\" contype=\"1\" conaffinity=\"2\"" << contact(surf) << "/>\n"
      << "    <body name=\"" << p << "_coxa\" pos=\"" << cx << " 0.01 0.004\"/>\n"
      << "    <body name=\"" << p << "_pretarsus\" pos=\"" << cx << " 0 " << r << "\">\n";
    for (const char *ax : {"1 0 0", "0 1 0", "0 0 1"})
      x << "      <joint type=\"slide\" axis=\"" << ax << "\"/>\n";
    x << "      <inertial pos=\"0 0 0\" mass=\"" << mass << "\" diaginertia=\"" << inertia << " " << inertia << " "
      << inertia << "\"/>\n      <geom name=\"" << p << "_pad\" type=\"sphere\" size=\"" << r
      << "\" contype=\"2\" conaffinity=\"1\" mass=\"0\"" << contact(pad) << "/>\n    </body>\n";
  }
  x << "  </worldbody>\n  <actuator>\n";
  for (int k = 0; k < 6; ++k) {
    const std::string p = std::string("u_") + nm_webots::fly::kLegPrefix[k];
    x << "    <adhesion name=\"" << p << "_adhesion\" body=\"" << p << "_pretarsus\" ctrlrange=\""
      << v(am->actuator_ctrlrange + 2 * act, 2) << "\" gain=\"" << am->actuator_gainprm[mjNGAIN * act] << "\"/>\n";
  }
  x << "  </actuator>\n  <custom>\n";
  for (int k = 0; k < 6; ++k)
    x << "    <text name=\"nmfoot:surf_" << k << "\" data=\"pad=" << grip.pad << " claw=" << grip.claw << "\"/>\n";
  x << "  </custom>\n</mujoco>\n";
  return x.str();
}

// The leg muscles' torque capacity (a body-model check, no physics run): per sex and leg DOF,
// at the neutral pose, the torque of every leg MN pulling one way at full excitation (Hill
// units: moment arm x peak force x share, force-length and force-velocity at 1, so an upper
// bound; tarsal MNs: their direct unit), both ways, in real N m and over the DOF's maximum
// torque (max_torque_model), with the number of MNs whose net torque on the DOF is each way.
// Writes capacity.csv.
void test_capacity(Bench &b, const std::string &out) {
  std::ofstream o(out + "/capacity.csv");
  o << "sex,dof,pos_real_Nm,neg_real_Nm,pos_of_max,neg_of_max,max_torque_real_Nm,mns_pos,mns_neg\n";
  for (int s = 0; s < 2; ++s) {
    b.reset(s, poses()[0], true);
    Fly &f = b.fly();
    const auto &body = nm_webots::fly::motor_body(f.male);
    const double scale = nm_webots::fly::torque_scale();
    std::vector<double> pos(kDofCount, 0.0), neg(kDofCount, 0.0);
    // Each MN's net torque per DOF (its units summed), so it counts once, by its net sign.
    std::vector<std::vector<double>> per_mn(f.map.outputs.size(), std::vector<double>(kDofCount, 0.0));
    for (std::size_t u = 0; u < f.legs.units(); ++u) {
      const auto &unit = f.legs.unit(u);
      if (!f.map.outputs[static_cast<std::size_t>(unit.output)].inert.empty())
        continue;
      const auto &g = f.legs.geometry(u);
      for (int d = 0; d < unit.dof_count; ++d) {
        const int i = unit.dof[d];
        const double qa = b.w.d->qpos[f.qadr[i]] + nm_webots::fly::joint_zero(i);
        const double arm = f.legs.lever_mm(u, d, qa);
        const double tq = unit.share * g.peak_force_uN * body.muscle_force_ratio * arm *
                          body.muscle_length_ratio * 1e-9 * scale;
        (tq > 0.0 ? pos : neg)[static_cast<std::size_t>(i)] += tq;
        per_mn[static_cast<std::size_t>(unit.output)][static_cast<std::size_t>(i)] += tq;
      }
    }
    for (const auto &dm : f.legs.direct()) {
      if (!f.map.outputs[static_cast<std::size_t>(dm.output)].inert.empty())
        continue;
      (dm.per_unit > 0.0 ? pos : neg)[static_cast<std::size_t>(dm.dof)] += dm.per_unit;
      per_mn[static_cast<std::size_t>(dm.output)][static_cast<std::size_t>(dm.dof)] += dm.per_unit;
    }
    for (int i = 0; i < kDofCount; ++i) {
      const std::string n = kDofs[i].motor;
      const bool leg = n.size() > 3 && n[2] == '_' && (n[0] == 'l' || n[0] == 'r') &&
                       (n[1] == 'f' || n[1] == 'm' || n[1] == 'h');
      if (!leg || f.act[i] < 0 || kDofs[i].kinematic)
        continue;
      int np = 0, nn = 0;
      for (const auto &row : per_mn) {
        np += row[static_cast<std::size_t>(i)] > 0.0;
        nn += row[static_cast<std::size_t>(i)] < 0.0;
      }
      const double mx = f.legs.torque_limit(i);
      const auto k = static_cast<std::size_t>(i);
      std::printf("capacity %s %-13s +%.3e / %.3e N m real (%+.3f / %+.3f of max %.2e), MNs %d / %d\n", sex(s), n.c_str(),
                  pos[k] / scale, neg[k] / scale, pos[k] / mx, neg[k] / mx, mx / scale, np, nn);
      o << sex(s) << "," << n << "," << pos[k] / scale << "," << neg[k] / scale << "," << pos[k] / mx << ","
        << neg[k] / mx << "," << mx / scale << "," << np << "," << nn << "\n";
    }
  }
}

// The tibia flexor calibration (vendor/se/fly_muscles.hpp, "Front-leg tibia flexion calibrated
// to Azevedo 2020" and "Middle- and hind-leg tibia flexion scaled by femur geometry"; a
// body-model check, no physics run). Per sex and leg, at FTi 90 degrees, isometric: each
// class's MNs, their share sum and their full-activation torque (uN mm real) and tibia-tip
// force (front: at Azevedo's 0.417 mm lever; middle and hind: at the leg's own tibia tip),
// the sum against the target (front 100 uN x 0.417 mm, middle and hind x femur L r^2; x r^4
// male) and the torque limit; then one MN of each class driven by 1 and 2 spikes 10 ms real
// apart and by a 500 ms real full drive through the world's own spike decoder (MnRateDrive)
// and activation, against Azevedo's single-spike forces (front leg: fast ~10 uN, intermediate
// ~1 uN, slow < 0.1 uN; two spikes ~1.6x one). Then the middle legs' TTM pool ("Middle-leg
// trochanter depression calibrated to Zumstein 2004") at the take-off posture: its MNs full
// against 101 uN x the lever, the TTMn alone, the sternotrochanter MNs sharing the unit, and
// the CTr limits. Writes fti_cal.csv and jump_cal.csv.
void test_fti_cal(Bench &b, const std::string &out) {
  std::ofstream o(out + "/fti_cal.csv");
  o << "sex,leg,class,mns,share_sum,full_uNmm,full_tip_uN,one_spike_tip_uN,two_spike_tip_uN,tetanus_tip_uN,"
       "t_peak_one_real_ms\n";
  std::ofstream oj(out + "/jump_cal.csv");
  oj << "sex,leg,group,mns,pitch_uNmm,roll_uNmm,pad_uN,target_pitch_uNmm,limit_pitch_uNmm,limit_roll_uNmm\n";
  static const char *kClass[3] = {"fast", "intermediate", "slow"};
  static constexpr double kTibiaTipMm[3] = {nm_webots::fly::kFrontTibiaProbeLeverMm, 0.667, 0.684};
  for (int s = 0; s < 2; ++s) {
    b.reset(s, poses()[0], true);
    Fly &f = b.fly();
    const auto &body = nm_webots::fly::motor_body(f.male);
    const double r4 = body.muscle_force_ratio * body.muscle_length_ratio;
    for (const char *leg : {"lf", "rf", "lm", "rm", "lh", "rh"}) {
      const auto leg_id = nm_webots::fly::leg_of_motor(std::string(leg) + "_fti");
      const double lever = kTibiaTipMm[nm_webots::fly::leg_segment(leg_id)];
      const double target = nm_webots::fly::tibia_flexor_target_uNmm(leg_id) * r4;
      const int dof = dof_index(std::string(leg) + "_fti");
      // anatomical angles: every DOF at neutral, this FTi where the unit (the left-front one,
      // moved by the leg's neutral offset) sits at its 90 degree calibration angle
      std::vector<double> q(kDofCount), qd(kDofCount, 0.0);
      for (int i = 0; i < kDofCount; ++i)
        q[static_cast<std::size_t>(i)] = kDofs[i].neutral_rad;
      q[static_cast<std::size_t>(dof)] =
          kDofs[dof].neutral_rad + nm_webots::fly::mirror_sign(std::string(leg) + "_fti") *
                                       (nm_webots::fly::kFrontTibiaCalibrationRad - kDofs[dof_index("lf_fti")].neutral_rad);
      const auto torque_of = [&](const FlyLegMuscles &legs, int output) {
        double t = 0.0;  // uN mm real, one output's units on this DOF
        for (std::size_t u = 0; u < legs.units(); ++u) {
          const auto &unit = legs.unit(u);
          if (output >= 0 && unit.output != output)
            continue;
          for (int d = 0; d < unit.dof_count; ++d) {
            if (unit.dof[d] != dof)
              continue;
            const double arm = legs.lever_mm(u, d, q[static_cast<std::size_t>(dof)]);
            t += unit.reading.force_uN * arm * body.muscle_length_ratio;
          }
        }
        return t;
      };
      // full activation: the muscles' own step with every output at 1, held 1 s real
      double sum = 0.0;
      std::array<std::vector<int>, 3> members;
      std::array<double, 3> share{0.0, 0.0, 0.0};
      for (std::size_t o2 = 0; o2 < f.map.outputs.size(); ++o2) {
        const auto &spec = f.map.outputs[o2];
        if (spec.flexor_class < 0 || spec.leg != leg_id)
          continue;
        members[static_cast<std::size_t>(spec.flexor_class)].push_back(static_cast<int>(o2));
        share[static_cast<std::size_t>(spec.flexor_class)] += spec.shares.empty() ? 0.0 : spec.shares[0];
      }
      const double dt = b.w.m->opt.timestep * 1e3;  // model ms
      const auto run_class = [&](const std::vector<int> &outs, int spikes, double full_ms_real, double *t_peak) {
        FlyLegMuscles legs(f.map, f.male);
        MnRateDrive drive;
        drive.configure(f.map, f.male);
        std::vector<double> exc(f.map.outputs.size(), 0.0), tq(kDofCount, 0.0);
        double now = 0.0, peak = 0.0;
        const double end = (full_ms_real > 0.0 ? full_ms_real : 300.0) * time_stretch();
        int fired = 0;
        while (now < end) {
          if (full_ms_real > 0.0) {
            std::fill(exc.begin(), exc.end(), 0.0);
            for (int o3 : outs)
              exc[static_cast<std::size_t>(o3)] = 1.0;
          } else {
            while (fired < spikes && now >= fired * 10.0 * time_stretch()) {
              for (int o3 : outs)
                drive.spike(static_cast<std::size_t>(o3), now);
              ++fired;
            }
            drive.excitation(now, exc);
          }
          std::fill(tq.begin(), tq.end(), 0.0);
          legs.step(exc, q.data(), qd.data(), dt, tq.data());
          double t = 0.0;
          for (int o3 : outs)
            t += torque_of(legs, o3);
          if (t > peak) {
            peak = t;
            if (t_peak)
              *t_peak = now / time_stretch();
          }
          now += dt;
        }
        return peak;
      };
      for (int c = 0; c < 3; ++c) {
        const auto &outs = members[static_cast<std::size_t>(c)];
        if (outs.empty()) {
          std::printf("fti_cal %s %s %-12s no MN\n", sex(s), leg, kClass[c]);
          o << sex(s) << "," << leg << "," << kClass[c] << ",0,0,0,0,0,0,0,0\n";
          continue;
        }
        const double full = run_class(outs, 0, 1000.0, nullptr);
        sum += full;
        double tp = 0.0;
        const double one = run_class({outs[0]}, 1, 0.0, &tp) / lever;
        const double two = run_class({outs[0]}, 2, 0.0, nullptr) / lever;
        const double tet = run_class({outs[0]}, 0, 500.0, nullptr) / lever;
        std::printf("fti_cal %s %s %-12s %2zu MNs share %.3f: all full %.2f uN mm = %.1f uN at the tip; one MN: 1 spike "
                    "%.3g uN (peak %.1f ms), 2 spikes %.3g uN (x%.2f), full %.3g uN\n",
                    sex(s), leg, kClass[c], outs.size(), share[static_cast<std::size_t>(c)], full, full / lever, one, tp,
                    two, one > 0.0 ? two / one : 0.0, tet);
        o << sex(s) << "," << leg << "," << kClass[c] << "," << outs.size() << "," << share[static_cast<std::size_t>(c)]
          << "," << full << "," << full / lever << "," << one << "," << two << "," << tet << "," << tp << "\n";
      }
      const double limit = f.legs.torque_limit(dof) / nm_webots::fly::torque_scale() * 1e9;
      std::printf("fti_cal %s %s total %.2f uN mm (target %.2f) = %.1f uN at the tip; limit %.2f uN mm (rating %.2f)\n",
                  sex(s), leg, sum, target, sum / lever, limit,
                  body.dofs[dof].max_torque_model / nm_webots::fly::torque_scale() * 1e9);
      check(std::fabs(sum / target - 1.0) < 0.02, std::string("fti_cal ") + sex(s) + " " + leg +
                                                       ": all flexor MNs full give the target torque (2 %)");
      check(limit >= sum, std::string("fti_cal ") + sex(s) + " " + leg + ": the limit passes it");
      check(std::fabs(limit / (sum * nm_webots::fly::kTibiaFlexorLimitHeadroom) - 1.0) < 0.03 ||
                limit <= body.dofs[dof].max_torque_model / nm_webots::fly::torque_scale() * 1e9 * 1.0001,
            std::string("fti_cal ") + sex(s) + " " + leg + ": the limit keeps the x1.242 headroom");
    }
    // the middle legs' TTM pool at the take-off posture
    for (const char *leg : {"lm", "rm"}) {
      const auto leg_id = nm_webots::fly::leg_of_motor(std::string(leg) + "_fti");
      const int pitch = dof_index(std::string(leg) + "_ctr_pitch");
      const int roll = dof_index(std::string(leg) + "_ctr_roll");
      const int fti = dof_index(std::string(leg) + "_fti");
      std::vector<double> q(kDofCount), qd(kDofCount, 0.0), tq(kDofCount, 0.0);
      for (int i = 0; i < kDofCount; ++i)
        q[static_cast<std::size_t>(i)] = kDofs[i].neutral_rad;
      q[static_cast<std::size_t>(pitch)] += nm_webots::fly::kJumpCtrPitchRad;
      q[static_cast<std::size_t>(fti)] += nm_webots::fly::kJumpFtiRad;
      const double dt = b.w.m->opt.timestep * 1e3;
      const double real = 1e9 / nm_webots::fly::torque_scale();  // model N m -> uN mm
      const auto full = [&](const std::vector<int> &outs, double *pt, double *rt) {
        FlyLegMuscles legs(f.map, f.male);
        std::vector<double> exc(f.map.outputs.size(), 0.0);
        for (int o3 : outs)
          exc[static_cast<std::size_t>(o3)] = 1.0;
        for (double now = 0.0; now < 1000.0 * time_stretch(); now += dt) {
          std::fill(tq.begin(), tq.end(), 0.0);
          legs.step(exc, q.data(), qd.data(), dt, tq.data());
        }
        *pt = tq[static_cast<std::size_t>(pitch)] * real;
        *rt = tq[static_cast<std::size_t>(roll)] * real;
      };
      std::vector<int> tdt, ttmn, sterno;
      for (std::size_t o2 = 0; o2 < f.map.outputs.size(); ++o2) {
        const auto &spec = f.map.outputs[o2];
        if (spec.leg != leg_id || spec.effector != nm_webots::fly::Effector::leg_muscle)
          continue;
        if (spec.tdt) {
          tdt.push_back(static_cast<int>(o2));
          if (spec.cell_type == "TTMn" || spec.cell_type.find("_TT") != std::string::npos)
            ttmn.push_back(static_cast<int>(o2));
        } else if (spec.peripheral_target == "sternotrochanter_extensor_muscle") {
          sterno.push_back(static_cast<int>(o2));
        }
      }
      const double target = nm_webots::fly::jump_target_uNmm() * r4;
      FlyLegMuscles limits(f.map, f.male);
      const double lp = limits.torque_limit(pitch) * real, lr = limits.torque_limit(roll) * real;
      const double lever = nm_webots::fly::kJumpLeverMm * body.muscle_length_ratio;
      double tdt_p = 0.0;
      for (auto [name, outs] : {std::pair<const char *, const std::vector<int> *>{"ttm_pool", &tdt},
                                {"ttmn_alone", &ttmn}, {"sternotrochanter", &sterno}}) {
        double p = 0.0, r = 0.0;
        if (!outs->empty())
          full(*outs, &p, &r);
        if (outs == &tdt)
          tdt_p = p;
        std::printf("jump_cal %s %s %-16s %zu MNs: CTr pitch %+.2f uN mm, roll %+.2f uN mm = %.1f uN at the pad "
                    "(target %.2f, limits %.2f / %.2f)\n",
                    sex(s), leg, name, outs->size(), p, r, p / lever, target, lp, lr);
        oj << sex(s) << "," << leg << "," << name << "," << outs->size() << "," << p << "," << r << ","
           << p / lever << "," << target << "," << lp << "," << lr << "\n";
      }
      check(!tdt.empty(), std::string("jump_cal ") + sex(s) + " " + leg + ": a TTM pool");
      check(std::fabs(std::fabs(tdt_p) / target - 1.0) < 0.02,
            std::string("jump_cal ") + sex(s) + " " + leg + ": the TTM pool full gives the jump torque (2 %)");
      check(lp >= std::fabs(tdt_p), std::string("jump_cal ") + sex(s) + " " + leg + ": the CTr pitch limit passes it");
    }
    // ThC protraction / retraction, TiTa depression / levation, CTr roll (fly_muscles.hpp,
    // "ThC protraction and retraction ..."): at neutral, isometric, each group's MNs fully
    // active for 1 s real through the muscles' own step, against the targets (x r^4 male).
    {
      static std::ofstream oc;
      if (s == 0) {
        oc.open(out + "/cap_cal.csv");
        oc << "sex,leg,quantity,mns,full_uNmm,target_uNmm,gain,limits_uNmm\n";
      }
      const double real = 1e9 / nm_webots::fly::torque_scale();
      const double dt = b.w.m->opt.timestep * 1e3;
      std::vector<double> q(kDofCount), qd(kDofCount, 0.0), tq(kDofCount, 0.0);
      for (int i = 0; i < kDofCount; ++i)
        q[static_cast<std::size_t>(i)] = kDofs[i].neutral_rad;
      const int flexor_unit = nm_webots::fly::muscle_index("LFTibia_flex_93434");
      const auto full = [&](const std::vector<int> &outs) {
        FlyLegMuscles legs(f.map, f.male);
        std::vector<double> exc(f.map.outputs.size(), 0.0);
        for (int o3 : outs)
          exc[static_cast<std::size_t>(o3)] = 1.0;
        for (double now = 0.0; now < 1000.0 * time_stretch(); now += dt) {
          std::fill(tq.begin(), tq.end(), 0.0);
          legs.step(exc, q.data(), qd.data(), dt, tq.data());
        }
        std::vector<double> r(kDofCount + 3, 0.0);
        for (int i = 0; i < kDofCount; ++i)
          r[static_cast<std::size_t>(i)] = tq[static_cast<std::size_t>(i)] * real;
        // after the DOFs: the tendon force (uN) of the active swing, stance and tibia flexor units
        for (std::size_t u = 0; u < legs.units(); ++u) {
          const auto &unit = legs.unit(u);
          if (exc[static_cast<std::size_t>(unit.output)] <= 0.0)
            continue;
          const auto grp = static_cast<int>(nm_webots::fly::thc_group(legs.geometry(u).name));
          if (grp > 0)
            r[static_cast<std::size_t>(kDofCount + grp - 1)] += unit.reading.force_uN;
          else if (unit.muscle == flexor_unit)
            r[static_cast<std::size_t>(kDofCount + 2)] += unit.reading.force_uN;
        }
        return r;
      };
      // Azevedo 2024 Fig. 4 fibre counts (T1; taken for T2/T3, an assumption): swing 9 + 19 + 5,
      // stance 7 + 18, tibia flexor 26 + 29. The implied force per fibre of each calibrated group
      // against the tibia flexor's (Azevedo 2020 calibration) is a plausibility check, not a test.
      constexpr double kSwingFibres = 33.0, kStanceFibres = 25.0, kFlexorFibres = 55.0;
      for (const char *leg : {"lf", "rf", "lm", "rm", "lh", "rh"}) {
        const auto leg_id = nm_webots::fly::leg_of_motor(std::string(leg) + "_fti");
        const int seg = nm_webots::fly::leg_segment(leg_id);
        const auto &cal = f.legs.calibration(leg_id);
        const int yaw = dof_index(std::string(leg) + "_thc_yaw"), pitch = dof_index(std::string(leg) + "_thc_pitch"),
                  rollc = dof_index(std::string(leg) + "_thc_roll"), tita = dof_index(std::string(leg) + "_tita"),
                  croll = dof_index(std::string(leg) + "_ctr_roll");
        std::vector<int> swing, stance, dep, lev;
        for (std::size_t o2 = 0; o2 < f.map.outputs.size(); ++o2) {
          const auto &spec = f.map.outputs[o2];
          if (spec.leg != leg_id || spec.effector != nm_webots::fly::Effector::leg_muscle || !spec.inert.empty())
            continue;
          if (spec.direct_dof >= 0) {
            const int t = nm_webots::fly::tarsal_muscle(spec.peripheral_target);
            if (t > 0)
              dep.push_back(static_cast<int>(o2));
            else if (t < 0)
              lev.push_back(static_cast<int>(o2));
            continue;
          }
          for (int m : spec.muscles) {
            const auto grp = nm_webots::fly::thc_group(nm_webots::fly::muscle_geometry(m, leg_id).name);
            if (grp == nm_webots::fly::ThcGroup::swing)
              swing.push_back(static_cast<int>(o2));
            else if (grp == nm_webots::fly::ThcGroup::stance)
              stance.push_back(static_cast<int>(o2));
          }
        }
        std::vector<int> flexors;
        for (std::size_t o2 = 0; o2 < f.map.outputs.size(); ++o2)
          if (f.map.outputs[o2].flexor_class >= 0 && f.map.outputs[o2].leg == leg_id)
            flexors.push_back(static_cast<int>(o2));
        const double flexor_fibre = full(flexors)[static_cast<std::size_t>(kDofCount + 2)] / kFlexorFibres;
        const double *wv = nm_webots::fly::kThcForeAftW[seg];
        const auto limits = [&](std::initializer_list<int> dofs) {
          std::string t;
          for (int i : dofs)
            t += (t.empty() ? "" : "/") + std::to_string(f.legs.torque_limit(i) * real);
          return t;
        };
        for (auto [name, outs, grp] :
             {std::tuple<const char *, const std::vector<int> *, int>{"thc_protraction", &swing, 1},
              {"thc_retraction", &stance, 2}}) {
          const auto r = full(*outs);
          const double fa = wv[0] * r[static_cast<std::size_t>(yaw)] + wv[1] * r[static_cast<std::size_t>(pitch)] +
                            wv[2] * r[static_cast<std::size_t>(rollc)];
          const double target = (grp == 1 ? 1.0 : -1.0) * cal.thc_target[grp] * r4;
          bool clipped = false;
          for (int i : {yaw, pitch, rollc})
            clipped = clipped || std::fabs(r[static_cast<std::size_t>(i)]) >= f.legs.torque_limit(i) * real * 0.9999;
          const double fibre = r[static_cast<std::size_t>(kDofCount + grp - 1)] / (grp == 1 ? kSwingFibres : kStanceFibres);
          std::printf("cap_cal %s %s %-16s %2zu MNs: fore-aft %+.2f uN mm (target %+.2f, gain x%.2f, model %+.2f); "
                      "yaw %+.2f pitch %+.2f roll %+.2f; limits %s%s; tendon %.0f uN = %.1f uN per Az24 fibre "
                      "(tibia flexor %.1f)\n",
                      sex(s), leg, name, outs->size(), fa, target, cal.thc_gain[grp], cal.thc_capacity[grp] * r4,
                      r[static_cast<std::size_t>(yaw)], r[static_cast<std::size_t>(pitch)],
                      r[static_cast<std::size_t>(rollc)], limits({yaw, pitch, rollc}).c_str(), clipped ? " CLIPPED" : "",
                      r[static_cast<std::size_t>(kDofCount + grp - 1)], fibre, flexor_fibre);
          oc << sex(s) << "," << leg << "," << name << "," << outs->size() << "," << fa << "," << target << ","
             << cal.thc_gain[grp] << "," << limits({yaw, pitch, rollc}) << "\n";
          check(!outs->empty() && std::fabs(fa / target - 1.0) < 0.02,
                std::string("cap_cal ") + sex(s) + " " + leg + ": " + name + " full gives the target (2 %)");
          check(!clipped, std::string("cap_cal ") + sex(s) + " " + leg + ": " + name + " not clipped by a limit");
        }
        for (auto [name, outs, depr] : {std::tuple<const char *, const std::vector<int> *, bool>{"tita_depression", &dep, true},
                                        {"tita_levation", &lev, false}}) {
          const auto r = full(*outs);
          const double t = r[static_cast<std::size_t>(tita)];
          const double target = (depr ? 1.0 : -1.0) * cal.tita_target[depr ? 0 : 1] * r4;
          std::printf("cap_cal %s %s %-16s %2zu MNs: TiTa %+.2f uN mm (target %+.2f); limit %s\n", sex(s), leg, name,
                      outs->size(), t, target, limits({tita}).c_str());
          oc << sex(s) << "," << leg << "," << name << "," << outs->size() << "," << t << "," << target << ",1,"
             << limits({tita}) << "\n";
          check(!outs->empty() && std::fabs(t / target - 1.0) < 0.02,
                std::string("cap_cal ") + sex(s) + " " + leg + ": " + name + " full gives the target (2 %)");
          check(std::fabs(t) < f.legs.torque_limit(tita) * real,
                std::string("cap_cal ") + sex(s) + " " + leg + ": " + name + " below the limit");
        }
        for (int k = 0; k < 2; ++k) {
          const double after = cal.roll_capacity[k] * cal.roll_gain[k] * r4;
          const double want = cal.roll_target * r4;
          std::printf("cap_cal %s %s ctr_roll_%s (%s): model %.3f uN mm, gain x%.2f -> %.3f (target %.3f); limit %s\n",
                      sex(s), leg, k == 0 ? "pos" : "neg", nm_webots::fly::ctr_roll_level_name(f.legs.roll_level()),
                      cal.roll_capacity[k] * r4, cal.roll_gain[k], after, want, limits({croll}).c_str());
          oc << sex(s) << "," << leg << ",ctr_roll_" << (k == 0 ? "pos" : "neg") << ",0," << after << "," << want << ","
             << cal.roll_gain[k] << "," << limits({croll}) << "\n";
          check(cal.roll_capacity[k] > 0.0 && after >= want * 0.9999,
                std::string("cap_cal ") + sex(s) + " " + leg + ": CTr roll " + (k == 0 ? "+" : "-") +
                    " capacity reaches the target");
        }
      }
    }
  }
}

// Fly-fly contact (preview issue 4a, 23 Dec 2026): the two bodies must not pass through each
// other. In the 6 s preview of 22 Dec the female's abdomen capsule and the male's thorax
// capsule sat 70-84 um (real) inside each other from 1.5 s on (MuJoCo's default 20 ms contact
// time constant on the body colliders), and the cuticle meshes reach up to 196 um (thorax),
// 105 um (head) and 81 um (abdomen) beyond those capsules. Physics only, no network:
//  1. every cuticle visual of the head, thorax and abdomen (materials thorax, head, eye,
//     abdomen*) has a collider of the same mesh on its body (MuJoCo collides a mesh through
//     its convex hull, so the cuticle cannot be inside the other fly unseen);
//  2. the female is set down on the floor, the male is lowered onto her abdomen until the
//     first fly-fly contact and dropped from 20 um above it; both run limp (no MN drive,
//     adhesion on) for 400 ms of fly time. The deepest fly-fly contact and the deepest
//     contact of a body or leg collider (not a tarsus) on the world, over the last 300 ms,
//     must be within kMaxSinkUm; the deepest overlap of the two flies' cuticle hulls at the
//     end (mj_geomDistance on the visual meshes) too.
void test_fly_contact(Bench &b, const std::string &out) {
  constexpr double kMaxSinkUm = 10.0;
  std::ofstream o(out + "/fly_contact.jsonl");
  const mjModel *m = b.w.m;
  const auto gname = [&](int g) {
    const char *n = mj_id2name(m, mjOBJ_GEOM, g);
    return std::string(n ? n : "");
  };
  const auto cuticle = [&](int g) {
    if (m->geom_type[g] != mjGEOM_MESH || m->geom_contype[g] != 0 || m->geom_conaffinity[g] != 0 ||
        m->geom_matid[g] < 0)
      return false;
    const char *mn = mj_id2name(m, mjOBJ_MATERIAL, m->geom_matid[g]);
    const std::string mat = mn ? mn : "";
    for (const char *k : {"_mat_thorax", "_mat_head", "_mat_eye", "_mat_abdomen"})
      if (mat.find(k) != std::string::npos)
        return true;
    return false;
  };
  std::array<std::vector<int>, 2> vis;
  for (int s = 0; s < 2; ++s) {
    const Fly &f = b.w.fly[s];
    for (int body : {f.root, f.head, f.abdomen}) {
      for (int g = 0; g < m->ngeom; ++g) {
        if (m->geom_bodyid[g] != body || !cuticle(g))
          continue;
        vis[static_cast<std::size_t>(s)].push_back(g);
        bool backed = false;
        for (int h = 0; h < m->ngeom && !backed; ++h)
          backed = m->geom_bodyid[h] == body && m->geom_type[h] == mjGEOM_MESH && m->geom_contype[h] != 0 &&
                   m->geom_dataid[h] == m->geom_dataid[g];
        check(backed, std::string("fly_contact ") + sex(s) + ": cuticle visual " + gname(g) +
                          " has a collider of its own mesh");
      }
    }
  }
  const double um = 1e6 / kBodyScale;  // real um per model m
  b.reset(0, poses()[0], true);
  b.run(300.0);  // the female settles on the floor (limp)
  Fly &fe = b.w.fly[0], &ma = b.w.fly[1];
  const auto root_of = [&](int g) { return m->body_rootid[m->geom_bodyid[g]]; };
  const int fr = m->body_rootid[fe.root], mr = m->body_rootid[ma.root];
  // deepest fly-fly contact and deepest non-tarsal fly-world contact (model m; < 0: inside)
  const auto deepest = [&](double &ff, double &fw) {
    ff = fw = 0.0;
    for (int c = 0; c < b.w.d->ncon; ++c) {
      const mjContact &con = b.w.d->contact[c];
      const int r1 = root_of(con.geom[0]), r2 = root_of(con.geom[1]);
      const bool f1 = r1 == fr || r1 == mr, f2 = r2 == fr || r2 == mr;
      if (f1 && f2 && r1 != r2)
        ff = std::min(ff, static_cast<double>(con.dist));
      else if (f1 != f2) {
        const int g = f1 ? con.geom[0] : con.geom[1];
        const std::string n = gname(g);
        if (n.find("tarsus") == std::string::npos && n.find("_pad") == std::string::npos)
          fw = std::min(fw, static_cast<double>(con.dist));
      }
    }
  };
  // the male upright above her abdomen, his thorax over it, lowered to the first contact
  mjtNum *q = b.w.d->qpos + ma.free_qpos;
  const mjtNum *ab = b.w.d->xpos + 3 * fe.abdomen;
  const double mstand = b.rest[static_cast<std::size_t>(ma.free_qpos + 2)];
  const double x0 = ab[0] + 0.004, y0 = ab[1];
  double hi = ab[2] + 2.0 * mstand, lo = ab[2] - mstand;
  const auto place = [&](double z) {
    const double at[7] = {x0, y0, z, 1, 0, 0, 0};
    std::copy(at, at + 7, q);
    std::fill(b.w.d->qvel + ma.free_qvel, b.w.d->qvel + ma.free_qvel + 6, 0.0);
    mj_forward(b.w.m, b.w.d);
    double ff, fw;
    deepest(ff, fw);
    bool touching = false;
    for (int c = 0; c < b.w.d->ncon && !touching; ++c) {
      const int r1 = root_of(b.w.d->contact[c].geom[0]), r2 = root_of(b.w.d->contact[c].geom[1]);
      touching = (r1 == fr && r2 == mr) || (r1 == mr && r2 == fr);
    }
    return touching && ff < 0.0;
  };
  for (int i = 0; i < 40; ++i) {
    const double mid = 0.5 * (lo + hi);
    (place(mid) ? lo : hi) = mid;
  }
  const double z_drop = hi + 20.0 / um;
  place(z_drop);
  double worst_ff = 0.0, worst_fw = 0.0, worst_ff_all = 0.0;
  const double dt_ms = b.w.m->opt.timestep * 1e3;
  const long n = std::lround(400.0 * time_stretch() / dt_ms), settle = std::lround(100.0 * time_stretch() / dt_ms);
  for (long i = 0; i < n; ++i) {
    for (Fly &f : b.w.fly)
      b.w.pre_step(f, dt_ms);
    mj_step(b.w.m, b.w.d);
    b.w.now_ms += dt_ms;
    b.w.gather(fe, ma, dt_ms);
    b.w.gather(ma, fe, dt_ms);
    double ff, fw;
    deepest(ff, fw);
    worst_ff_all = std::min(worst_ff_all, ff);
    if (i >= settle) {
      worst_ff = std::min(worst_ff, ff);
      worst_fw = std::min(worst_fw, fw);
    }
  }
  // the cuticle hulls of the two flies at the end
  double hull = 1e9;
  std::string pair;
  for (int g1 : vis[0])
    for (int g2 : vis[1]) {
      const double dd = mj_geomDistance(b.w.m, b.w.d, g1, g2, 0.002, nullptr);
      if (dd < hull) {
        hull = dd;
        pair = gname(g1) + "/" + gname(g2);
      }
    }
  const double male_up = b.w.d->xmat[9 * ma.root + 8];
  const double male_z_mm = b.w.d->xpos[3 * ma.root + 2] / kBodyScale * 1e3;
  std::printf("fly_contact: male dropped from %.1f um above the first contact; deepest fly-fly contact %.2f um "
              "(%.2f um incl. the first 100 ms), deepest body/leg collider on the world %.2f um, cuticle hulls "
              "%.2f um (%s); male up_z %.3f, thorax %.3f mm\n",
              20.0, worst_ff * um, worst_ff_all * um, worst_fw * um, hull * um, pair.c_str(), male_up, male_z_mm);
  o << "{\"deepest_fly_fly_um\":" << worst_ff * um << ",\"deepest_fly_fly_all_um\":" << worst_ff_all * um
    << ",\"deepest_collider_world_um\":" << worst_fw * um << ",\"cuticle_hull_um\":" << hull * um
    << ",\"cuticle_hull_pair\":\"" << pair << "\",\"male_up_z\":" << male_up << ",\"male_thorax_mm\":" << male_z_mm
    << "}\n";
  check(b.finite(), "fly_contact: finite");
  check(worst_ff * um > -kMaxSinkUm, "fly_contact: the flies' colliders stay within " +
                                         std::to_string(kMaxSinkUm) + " um of each other's surface (" +
                                         std::to_string(worst_ff * um) + " um)");
  check(worst_fw * um > -kMaxSinkUm, "fly_contact: no body or leg collider sinks more than " +
                                         std::to_string(kMaxSinkUm) + " um into the world (" +
                                         std::to_string(worst_fw * um) + " um)");
  check(hull * um > -kMaxSinkUm, "fly_contact: the cuticle hulls overlap by less than " + std::to_string(kMaxSinkUm) +
                                     " um (" + std::to_string(hull * um) + " um, " + pair + ")");
}

// The pad law under tension (fly_feet.hpp "tension"): a pad pulled off its surface with a
// share of its own holding force F (so the net normal force is F less the pull) holds the
// law's shear, 3.36 F, and slides just beyond it. No fly here: single pads (unit_pad_model)
// with the pad's own law, relaxed (no LTM: c = the passive contact). Each is set down with a
// light press, let go smoothly, then pulled off and sheared along the surface at an angle theta from the
// direction towards the body (90, 60 and 20 degrees), smoothly up to 0.97 of the law's slip
// shear T* (slip_shear), held 100 ms, raised to 1.03 T*, then to 1.5 T* (where it slips). The shear runs along the contact
// frame's first tangent, where MuJoCo's pyramidal cone holds mu N; one case runs on the
// pyramid's diagonal (mu N / sqrt 2: less than the law, never more), one is pulled with 80 %
// of F so that its coefficient takes the cap (kTensileMuCap). A control without the tension
// rule (tensile_mu_cap 0: friction on the net normal only) runs beside, for comparison.
void test_tension(Bench &b, const std::string &out) {
  std::ofstream o(out + "/tension.jsonl");
  struct Case {
    const char *name;
    double theta_deg, pull;
    bool diagonal;
  };
  const Case cases[6] = {{"no_pull_90", 90, 0.0, false},       {"pull50_90", 90, 0.5, false},
                         {"pull50_60", 60, 0.5, false},        {"pull50_20", 20, 0.5, false},
                         {"pull50_90_diagonal", 90, 0.5, true}, {"pull80_90_capped", 90, 0.8, false}};
  const mjModel *am = b.w.m;
  const int lid = mj_name2id(am, mjOBJ_GEOM, "chamber_lid");
  const double um_real = kBodyScale * 1e-6;  // model m per real um
  for (int s = 0; s < 2; ++s) {
    const std::string pre = s ? "m_lf" : "f_lf";
    const int pad = mj_name2id(am, mjOBJ_GEOM, (pre + "_pad").c_str());
    const int act = mj_name2id(am, mjOBJ_ACTUATOR, (pre + "_adhesion").c_str());
    const int body = mj_name2id(am, mjOBJ_BODY, (pre + "_pretarsus").c_str());
    if (pad < 0 || act < 0 || body < 0 || lid < 0) {
      check(false, std::string(sex(s)) + " pad, adhesion or lid not found");
      continue;
    }
    // The pad's mass: a sixth of the fly's (the standing fly's share behind each foot), so
    // the contact is as soft as a loaded foot's. MuJoCo's soft contact sinks in by about
    // (F / mass) x its compliance: a free claw of the pretarsus's own mass (2.7e-8 model kg)
    // sinks 47 um (real) into the surface at mu 3.36 and falls through it at the cap, a
    // property of the free test body, not of the law. FOOT_DIAG_TENSION_MASS=pretarsus
    // (diagnostics only) uses that mass.
    const double weight = body_weight_model_n(s == 1);
    const char *mass_env = std::getenv("FOOT_DIAG_TENSION_MASS");
    const bool own = mass_env && std::string(mass_env) == "pretarsus";
    const double mass = own ? (am->body_mass[body] > 0.0 ? am->body_mass[body] : 0.1 * am->body_mass[am->body_parentid[body]])
                            : weight / 9.81 / 6.0;
    const std::string path = out + "/tension_" + sex(s) + ".xml";
    std::ofstream(path) << unit_pad_model(am, pad, act, mass, lid, b.w.grips.of(lid));
    for (int control = 0; control < 2; ++control) {
      char err[1000] = "";
      mjModel *um = mj_loadXML(path.c_str(), nullptr, err, sizeof err);
      if (!um) {
        check(false, std::string(sex(s)) + " unit pad model: " + err);
        break;
      }
      mjData *ud = mj_makeData(um);
      nm_fly_feet::GripMap grips;
      grips.configure(um);
      nm_fly_feet::FootConfig cfg = b.w.foot_cfg;
      cfg.adhesion = true;
      if (control)
        cfg.tensile_mu_cap = 0.0;
      nm_fly_feet::FlyFeet feet;
      const nm_webots::fly::FlyMotorMap map;
      const nm_webots::fly::FlyLegMuscles legs;
      if (!feet.configure(um, "u_", map, cfg)) {
        check(false, std::string(sex(s)) + " unit pads not found");
        mj_deleteData(ud);
        mj_deleteModel(um);
        break;
      }
      const double dt_ms = um->opt.timestep * 1e3;
      const double real_per_step = dt_ms / time_stretch();
      const double press = 0.1 * weight;
      struct State {
        V u{}, t1{}, t2{}, start{}, at_hold{};
        double pyramid = 1.0, tstar = 0.0, tpred = 0.0, c = 0.0, T = 0.0;
        double onset = -1.0, onset_ms = -1.0, onset_fric = -1.0;  // T / T*, real ms, friction / (3.36 F)
        double onset_solver = -1.0;  // friction / (the contact's mu x its normal force) at the slip
        double peak_solver = 0.0;    // the most friction / (mu N) the contact held before the slip
        double reg_mu = -1.0;        // MuJoCo's regularised-cone mu / the contact's mu, at the peak
        double hold_um = -1.0, hold_fric = -1.0, end_um = 0.0;
        bool slid = false, holding = false;
      };
      std::array<State, 6> st{};
      // tangential (on the pad) and normal contact force of a pad, and the contacts' friction
      // limit (mu x normal), model N
      const auto pad_forces = [&](int k, double *tang, double *normal, double *limit, double *reg = nullptr) {
        *tang = *normal = *limit = 0.0;
        if (reg)
          *reg = 0.0;
        const int g = feet.feet()[static_cast<std::size_t>(k)].geom;
        for (int c = 0; c < ud->ncon; ++c) {
          const mjContact &con = ud->contact[c];
          if ((con.geom[0] != g && con.geom[1] != g) || con.efc_address < 0)
            continue;
          mjtNum f[6];
          mj_contactForce(um, ud, c, f);
          *normal += f[0];
          *tang += std::hypot(f[1], f[2]);
          *limit += con.friction[0] * f[0];
          if (reg)
            *reg += con.mu * f[0];
        }
      };
      const long n = std::lround(530.0 / real_per_step);
      bool framed = false;
      // FOOT_DIAG_TENSION_DUMP (diagnostics only): pads 0, 1 and 5 every real ms
      std::ofstream dump;
      if (std::getenv("FOOT_DIAG_TENSION_DUMP"))
        dump.open(out + "/tension_dump_" + sex(s) + (control ? "_control" : "") + ".jsonl");
      const long dump_every = std::max(1L, std::lround(1.0 / real_per_step));
      for (long i = 0; i <= n; ++i) {
        const double tr = static_cast<double>(i) * real_per_step;
        feet.step(um, ud, grips, legs, dt_ms);
        if (!framed && tr >= 50.0) {
          // the contact frames of the seated pads: the shear's direction, and the coxa set at
          // theta from it, towards the body
          framed = true;
          for (int c = 0; c < ud->ncon; ++c)
            for (int k = 0; k < 6; ++k) {
              const auto &f = feet.feet()[static_cast<std::size_t>(k)];
              if (ud->contact[c].geom[0] != f.geom && ud->contact[c].geom[1] != f.geom)
                continue;
              State &q = st[static_cast<std::size_t>(k)];
              q.t1 = Bench::point(ud->contact[c].frame + 3);
              q.t2 = Bench::point(ud->contact[c].frame + 6);
            }
          for (int k = 0; k < 6; ++k) {
            State &q = st[static_cast<std::size_t>(k)];
            const Case &cs = cases[k];
            q.u = cs.diagonal ? (q.t1 + q.t2) * (1.0 / std::sqrt(2.0)) : q.t1;
            // the solver's friction limit along u over mu N: elliptic cones 1; pyramidal ones
            // the diamond |f1| + |f2| <= mu N, and with noslip (which keeps each edge pair's
            // share of N) the square |f1|, |f2| <= mu N / 2 (measured, round 9)
            const double a1 = std::fabs(dot(q.u, q.t1)), a2 = std::fabs(dot(q.u, q.t2));
            q.pyramid = um->opt.cone == mjCONE_ELLIPTIC ? 1.0
                        : um->opt.noslip_iterations > 0 ? 0.5 / std::max(a1, a2)
                                                        : 1.0 / (a1 + a2);
            const V up{0, 0, 1}, side = cross(up, q.u);
            const double th = cs.theta_deg * M_PI / 180.0;
            const V prox = q.u * std::cos(th) + side * std::sin(th);
            const auto &f = feet.feet()[static_cast<std::size_t>(k)];
            const V pos = Bench::point(ud->xpos + 3 * f.body) + prox * 0.01 + V{0, 0, 0.004};
            std::copy(pos.begin(), pos.end(), um->body_pos + 3 * f.coxa);
          }
          mj_forward(um, ud);
        }
        const auto smooth = [](double x) { return 0.5 - 0.5 * std::cos(M_PI * std::clamp(x, 0.0, 1.0)); };
        for (int k = 0; k < 6; ++k) {
          State &q = st[static_cast<std::size_t>(k)];
          const Case &cs = cases[k];
          const auto &f = feet.feet()[static_cast<std::size_t>(k)];
          if (tr >= 70.0 && q.tstar == 0.0) {
            // the law's slip shear for this pad's contact now (relaxed: no claws, no LTM)
            q.c = f.contact;
            const double full = um->actuator_gainprm[mjNGAIN * f.act];
            const double cfree = q.c * cfg.shear_free_bw / nm_fly_feet::kFootFullBw * full, cfull = q.c * full;
            const double cos_t = std::cos(cs.theta_deg * M_PI / 180.0);
            q.tstar = slip_shear(cfg.shear_ratio, cos_t, cfree, cfull, cfg.shear_slope);
            double k_held = cfg.shear_ratio;  // shear held per newton of F, as the code holds it
            if (cs.pull > 0.0)
              k_held = cfg.tensile_mu_cap > 0.0 ? std::min(cfg.shear_ratio, cfg.tensile_mu_cap * (1.0 - cs.pull))
                                                : cfg.shear_ratio * (1.0 - cs.pull);
            q.tpred = slip_shear(q.pyramid * k_held, cos_t, cfree, cfull, cfg.shear_slope);
            q.start = Bench::point(ud->xpos + 3 * f.body);
          }
          // the shear, as a share of T*: up to 0.97, held, up to 1.03, held
          double share = 0.0;
          if (tr >= 70.0)
            share = tr < 370.0   ? 0.97 * smooth((tr - 70.0) / 200.0)
                    : tr < 430.0 ? 0.97 + 0.06 * smooth((tr - 370.0) / 10.0)
                                 : 1.03 + 0.47 * smooth((tr - 430.0) / 100.0);  // where it does slip
          q.T = share * q.tstar;
          double away = 0.0;
          if (tr < 50.0)  // pressed on, then let go smoothly (a sudden release bounces it off)
            away = -press * (1.0 - smooth((tr - 20.0) / 30.0));
          else
            away = cs.pull * f.applied * smooth((tr - 50.0) / 20.0);
          mjtNum *x = ud->xfrc_applied + 6 * f.body;
          std::fill(x, x + 6, 0.0);
          if (!q.slid) {
            const V force = q.u * q.T + V{0, 0, away};
            std::copy(force.begin(), force.end(), x);
          }
        }
        mj_step(um, ud);
        for (int k = 0; k < 6; ++k) {
          State &q = st[static_cast<std::size_t>(k)];
          const auto &f = feet.feet()[static_cast<std::size_t>(k)];
          const V now = Bench::point(ud->xpos + 3 * f.body);
          const double moved = tr < 70.0 ? 0.0 : std::hypot(now[0] - q.start[0], now[1] - q.start[1]) / um_real;
          if (dump.is_open() && (k == 0 || k == 1 || k == 5) && i % dump_every == 0) {
            const int dof = um->jnt_dofadr[um->body_jntadr[f.body]];
            dump.precision(6);
            dump << "{\"t\":" << tr << ",\"pad\":" << k << ",\"applied\":" << f.applied << ",\"load\":" << f.load
                 << ",\"contact\":" << f.contact << ",\"shear\":" << f.shear << ",\"mu\":" << um->geom_friction[3 * f.geom]
                 << ",\"act_force\":" << ud->actuator_force[f.act] << ",\"ctrl\":" << ud->ctrl[f.act] << ",\"T\":" << q.T
                 << ",\"qfrc_act\":[" << ud->qfrc_actuator[dof] << "," << ud->qfrc_actuator[dof + 1] << ","
                 << ud->qfrc_actuator[dof + 2] << "],\"qfrc_con\":[" << ud->qfrc_constraint[dof] << ","
                 << ud->qfrc_constraint[dof + 1] << "," << ud->qfrc_constraint[dof + 2] << "],\"v\":["
                 << ud->qvel[dof] << "," << ud->qvel[dof + 1] << "," << ud->qvel[dof + 2] << "],\"z\":" << now[2]
                 << ",\"moved_um\":" << moved << ",\"contacts\":[";
            bool first = true;
            for (int c = 0; c < ud->ncon; ++c) {
              const mjContact &con = ud->contact[c];
              if (con.geom[0] != f.geom && con.geom[1] != f.geom)
                continue;
              mjtNum cf[6] = {0, 0, 0, 0, 0, 0};
              if (con.efc_address >= 0)
                mj_contactForce(um, ud, c, cf);
              dump << (first ? "" : ",") << "{\"dist\":" << con.dist << ",\"inc\":" << con.includemargin
                   << ",\"exclude\":" << con.exclude << ",\"cmu\":" << con.mu
                   << ",\"efc\":" << con.efc_address << ",\"g0\":" << con.geom[0] << ",\"mu\":" << con.friction[0]
                   << ",\"f\":[" << cf[0] << "," << cf[1] << "," << cf[2] << "],\"n\":[" << con.frame[0] << ","
                   << con.frame[1] << "," << con.frame[2] << "]}";
              first = false;
            }
            dump << "]}\n";
          }
          if (tr < 70.0 || q.slid)
            continue;
          q.end_um = moved;
          double tang = 0.0, normal = 0.0, limit = 0.0, reg = 0.0;
          pad_forces(k, &tang, &normal, &limit, &reg);
          const double law = cfg.shear_ratio * f.applied;
          if (q.onset < 0.0 && limit > 0.0 && tang / limit > q.peak_solver) {
            q.peak_solver = tang / limit;
            q.reg_mu = reg / limit;
          }
          // the slip: 0.005 um (real) from where the shear began (a held pad creeps < 1e-12 um;
          // a sliding pad at mu 3.4-12 lifts off its contact within ~2 ms, MuJoCo's convex
          // contact model separating sliding surfaces in proportion to mu)
          if (q.onset < 0.0 && moved > 0.005) {
            q.onset = q.T / q.tstar;
            q.onset_ms = tr;
            q.onset_fric = law > 0.0 ? tang / law : -1.0;
            q.onset_solver = limit > 0.0 ? tang / limit : -1.0;
          }
          if (tr >= 270.0 && !q.holding) {
            q.holding = true;
            q.at_hold = now;
          }
          if (tr >= 369.0 && q.hold_um < 0.0) {
            q.hold_um = std::hypot(now[0] - q.at_hold[0], now[1] - q.at_hold[1]) / um_real;
            q.hold_fric = law > 0.0 ? tang / law : -1.0;
          }
          if (moved > 50.0) {  // well off: stop pushing it and hold it still
            q.slid = true;
            std::fill(ud->qvel + um->jnt_dofadr[um->body_jntadr[f.body]],
                      ud->qvel + um->jnt_dofadr[um->body_jntadr[f.body]] + 3, 0.0);
          }
        }
      }
      for (int k = 0; k < 6; ++k) {
        const State &q = st[static_cast<std::size_t>(k)];
        const Case &cs = cases[k];
        const auto &f = feet.feet()[static_cast<std::size_t>(k)];
        const double expect = q.tpred / q.tstar;
        o << "{\"fly\":\"" << sex(s) << "\",\"control\":" << (control ? "true" : "false") << ",\"case\":\"" << cs.name
          << "\",\"theta_deg\":" << cs.theta_deg << ",\"pull_of_F\":" << cs.pull
          << ",\"tensile_mu_cap\":" << cfg.tensile_mu_cap << ",\"pyramid\":" << q.pyramid << ",\"contact\":" << q.c
          << ",\"tstar_bw\":" << q.tstar / weight << ",\"expected_slip_of_tstar\":" << expect
          << ",\"slip_of_tstar\":" << q.onset << ",\"slip_ms\":" << q.onset_ms
          << ",\"friction_at_slip_of_law\":" << q.onset_fric << ",\"friction_at_slip_of_mu_n\":" << q.onset_solver
          << ",\"peak_friction_of_mu_n\":" << q.peak_solver << ",\"regularised_mu_of_mu\":" << q.reg_mu
          << ",\"hold_moved_um\":" << q.hold_um
          << ",\"friction_in_hold_of_law\":" << q.hold_fric << ",\"moved_um\":" << q.end_um
          << ",\"cap_steps\":" << f.capped << "}\n";
        char what[512];
        std::snprintf(what, sizeof what,
                      "%s pad %s%s (shear %g deg from the body, pulled off with %g of F): slips at %.3f T* "
                      "(expected %.3f; T* %.3f bw, contact %.3f, pyramid %.3f), friction at slip %.3f of 3.36 F "
                      "and %.3f of the contact's mu N (peak held %.4f mu N, cone mu %.4f mu), held 0.97 T* moving %.2g um "
                      "in 100 ms, cap steps %ld",
                      sex(s), control ? "CONTROL (friction on the net normal) " : "", cs.name, cs.theta_deg, cs.pull,
                      q.onset, expect, q.tstar / weight, q.c, q.pyramid, q.onset_fric, q.onset_solver, q.peak_solver,
                      q.reg_mu, q.hold_um,
                      f.capped);
        if (control) {
          std::printf("info %s\n", what);
          continue;
        }
        // Solver tolerance: MuJoCo's elliptic cone with noslip holds up to 3 % more friction than
        // mu N at mu 3.4-6.7 and up to 5.4 % at the cap (unit test, round 9)
        constexpr double kSolverTolerance = 0.05;
        bool ok = q.onset > 0.0 && q.onset / expect >= 0.97 && q.onset / expect <= 1.0 + kSolverTolerance &&
                  q.onset <= 1.0 + kSolverTolerance;
        if (expect > 0.999)  // the law itself: holds 0.97 T*, slides just beyond T*
          ok = ok && q.hold_um >= 0.0 && q.hold_um < 1.0;
        if (cs.pull >= 0.8)
          ok = ok && f.capped > 0;
        check(ok, what);
      }
      mj_deleteData(ud);
      mj_deleteModel(um);
    }
  }
}

}  // namespace

int main(int argc, char **argv) {
  if (argc < 6) {
    std::printf("usage: foot_adhesion_tests ARENA.xml FEMALE_LABELS MALE_LABELS OUT_DIR hold|pull|rebora|step|floor|senses|walk|tension|fly_contact|capability|stand_height...\n");
    return 2;
  }
  // Wall-clock cost (diagnostic): MuJoCo's control callback runs once per mj_step and mj_forward,
  // so the model time it counts is the physics stepped, nothing set here acts on the model.
  static double model_s = 0.0;
  mjcb_control = [](const mjModel *m, mjData *) { model_s += m->opt.timestep; };
  Bench b(argv[1], argv[2], argv[3]);
  const std::string out = argv[4];
  mkdir(out.c_str(), 0755);
  for (int i = 5; i < argc; ++i) {
    const std::string t = argv[i];
    std::printf("== %s\n", t.c_str());
    const auto wall0 = std::chrono::steady_clock::now();
    const double model0 = model_s;
    if (t == "hold")
      test_hold(b, out);
    else if (t == "pull")
      test_pull(b, out);
    else if (t == "rebora")
      test_rebora(b, out);
    else if (t == "step")
      test_step(b, out);
    else if (t == "floor")
      test_floor(b, out);
    else if (t == "senses")
      test_senses(b, out);
    else if (t == "walk")
      test_walk(b, out);
    else if (t == "tension")
      test_tension(b, out);
    else if (t == "shear_probe")
      test_shear_probe(b, out);
    else if (t == "capacity")
      test_capacity(b, out);
    else if (t == "fti_cal")
      test_fti_cal(b, out);
    else if (t == "fly_contact")
      test_fly_contact(b, out);
    else if (t == "capability")
      test_capability(b, out);
    else if (t == "stand_height")
      test_stand_height(b, out);
    else if (t.rfind("diag:", 0) == 0)
      test_diag(b, out, t);
    else {
      std::printf("unknown test %s\n", t.c_str());
      return 2;
    }
    const double wall = std::chrono::duration<double>(std::chrono::steady_clock::now() - wall0).count();
    const double real = (model_s - model0) / time_stretch();
    std::printf("[timing] %s: %.1f s wall for %.3f s of physics (model) = %.3f s real; %.1f s wall per real s (cone %s)\n",
                t.c_str(), wall, model_s - model0, real, real > 0.0 ? wall / real : -1.0,
                b.w.m->opt.cone == mjCONE_ELLIPTIC ? "elliptic" : "pyramidal");
    std::fflush(stdout);
  }
  std::printf("%d failed checks\n", failures);
  return failures ? 1 : 0;
}
