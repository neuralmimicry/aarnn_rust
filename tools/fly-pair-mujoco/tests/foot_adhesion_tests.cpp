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
// TEST: hold | pull | step | floor | senses | walk (each writes OUT_DIR/<test>.jsonl; hold also
// writes one physics_trace.jsonl per case for render_trace.py). Exits non-zero on a failed
// check.
//
// How a fly gets onto a wall: it is set down on the surface with gravity pressing it on, as
// on a floor; then gravity is turned to its true direction in 0.07 s of fly time. This is
// the test in which a surface with a standing fly is tilted.

#define FLY_PAIR_WORLD_LIBRARY
#include "../fly_pair_world.cpp"

#include <functional>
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

// Places on the arena's own surfaces (model m): the chamber stands at (-0.008, 0.002), its
// wall's inner faces are 0.048 out and its lid's underside 0.036 up.
std::vector<Pose> poses() {
  const double a = 10.5 * 9.0 * M_PI / 180.0;  // the wall box behind the pair
  const V in{-std::cos(a), -std::sin(a), 0.0}, up{0, 0, 1};
  const V wall = V{-0.008, 0.002, 0.018} + in * -0.048;
  const double c = wall_clearance();
  return {{"floor", {-0.030, -0.008, 0.0}, up, {1, 0, 0}},
          {"wall_head_up", wall, in, up, c},
          {"wall_head_down", wall, in, up * -1.0, c},
          {"wall_sideways", wall, in, cross(up, in), c},
          {"lid_inverted", {-0.008, 0.002, 0.036}, {0, 0, -1}, {1, 0, 0}}};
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

  Bench(const std::string &model, const std::string &fl, const std::string &ml) {
    w.eye_ms = 0.0;
    w.load(model);
    w.setup_fly(w.fly[0], "f_", false, fl);
    w.setup_fly(w.fly[1], "m_", true, ml);
    diag_overrides();
    rest.assign(w.d->qpos, w.d->qpos + w.m->nq);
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
    if (const char *s = env("FOOT_DIAG_PEEL_DEG"))
      w.foot_cfg.peel_deg = std::atof(s);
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
    if (const char *s = env("FOOT_DIAG_ARMATURE"))  // on every TiTa and TaTa joint
      for (int j = 0; j < w.m->njnt; ++j) {
        const char *n = mj_id2name(w.m, mjOBJ_JOINT, j);
        const std::string name = n ? n : "";
        if (name.find("_tita") != std::string::npos || name.find("_tata") != std::string::npos)
          w.m->dof_armature[w.m->jnt_dofadr[j]] = std::atof(s);
      }
    std::printf("diag overrides: solimp %s noslip %d cone %d impratio %g peel %g attach %g shear %g ltm_tita %g passive %g band %d armature %s\n",
                env("FOOT_DIAG_SOLIMP") ? env("FOOT_DIAG_SOLIMP") : "-", w.m->opt.noslip_iterations,
                w.m->opt.cone, w.m->opt.impratio, w.foot_cfg.peel_deg, w.foot_cfg.attach_ms,
                w.foot_cfg.shear_ratio, ltm_tita_scale, w.foot_cfg.passive_fraction,
                static_cast<int>(w.foot_cfg.band_falloff), env("FOOT_DIAG_ARMATURE") ? env("FOOT_DIAG_ARMATURE") : "-");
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
    weight = body_weight_model_n(f.male);
    stand = rest[static_cast<std::size_t>(f.free_qpos + 2)];
    const V x = p.ahead, z = p.normal, y = cross(z, x);
    const mjtNum r[9] = {x[0], y[0], z[0], x[1], y[1], z[1], x[2], y[2], z[2]};
    mjtNum *q = w.d->qpos + f.free_qpos;
    const V at = p.at + p.normal * (stand + p.clear);
    std::copy(at.begin(), at.end(), q);
    mju_mat2Quat(q + 3, r);
    park_other();
    gravity(p.normal * -1.0);
    mj_forward(w.m, w.d);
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
    for (Fly &f : w.fly)
      w.pre_step(f, dt_ms);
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
  void pull_pad(const nm_fly_feet::FlyFeet::Foot &foot, double down) {
    mjtNum *x = w.d->xfrc_applied + 6 * foot.body;
    const V arm = point(w.d->geom_xpos + 3 * foot.geom) + point(w.d->xipos + 3 * foot.body) * -1.0;
    const V force{0, 0, -down}, torque = cross(arm, force);
    std::copy(force.begin(), force.end(), x);
    std::copy(torque.begin(), torque.end(), x + 3);
  }

  V thorax() { return point(w.d->xpos + 3 * fly().root); }
  static V point(const mjtNum *p) { return {p[0], p[1], p[2]}; }
  // Some part of the fly touches a world geom other than the pose's surface (it slid or fell
  // onto the floor, the lid or another wall box).
  bool off_surface(const std::string &pose) {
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
          return true;
      }
    }
    return false;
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
    const double t0 = w.now_ms, dur = 70.0 * time_stretch();
    run(70.0, [&] {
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
  };
  // ltm_10hz_adhesion_off: the same muscle drive without attachment, the control of ltm_10hz
  const Case cases[] = {{"adhesion_off", false, 0.0},
                        {"passive", true, 0.0},
                        {"ltm_10hz", true, 10.0},
                        {"ltm_10hz_adhesion_off", false, 10.0}};
  for (int s = 0; s < 2; ++s)
    for (const Pose &p : poses())
      for (const Case &c : cases) {
        const std::string dir = out + "/" + sex(s) + "_" + p.name + "_" + c.name;
        if (!diag_only(std::string(sex(s)) + "_" + p.name + "_" + c.name))
          continue;
        b.reset(s, p, c.adhesion);
        mkdir(dir.c_str(), 0755);
        Trace trace(b, dir + "/physics_trace.jsonl", std::string(sex(s)) + " " + p.name + " " + c.name, 16);
        const auto each = [&] { trace(b); };
        b.ltm_hz = c.ltm_hz;
        b.tilt(p, each);
        const V p0 = b.thorax();
        const auto on0 = b.pads_on_surface(p.name);
        std::array<V, 6> at0{};
        for (int l = 0; l < 6; ++l)
          at0[static_cast<std::size_t>(l)] = b.pad_at(l);
        int pads0 = 0;
        for (bool x : on0)
          pads0 += x;
        double other_ms = -1.0, late_speed = 0.0;
        long late = 0;
        const double t0 = b.w.now_ms;
        b.run(1000.0, [&] {
          trace(b);
          const double real = (b.w.now_ms - t0) / time_stretch();
          if (other_ms < 0.0 && b.off_surface(p.name))
            other_ms = real;
          if (real > 700.0) {
            late_speed += b.speed() * b.speed();
            ++late;
          }
        });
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
        // pulvillus' length)
        const bool held = b.finite() && pads1 >= 3 && slip < 0.1;
        o << "{\"fly\":\"" << sex(s) << "\",\"pose\":\"" << p.name << "\",\"case\":\"" << c.name << "\",\"held\":"
          << (held ? "true" : "false") << ",\"pads_at_tilt\":" << pads0 << ",\"pads_end\":" << pads1
          << ",\"foot_slip_mm\":" << slip << ",\"other_surface_ms\":" << other_ms << ",\"drift_mm\":" << drift
          << ",\"late_rms_mm_s\":" << rms << ",\"hold_bw\":" << b.hold() << ",\"feet\":" << feet_json(b.fly())
          << "}\n";
        o.flush();
        const bool expect = c.adhesion || p.name == "floor";
        char what[200];
        std::snprintf(what, sizeof what, ": %s (pads on %d -> %d, foot slip %.3f mm, body drift %.2f mm, rms %.2f mm/s)",
                      held ? "holds" : "falls", pads0, pads1, slip, drift, rms);
        check(held == expect, std::string(sex(s)) + " " + p.name + " " + c.name + what);
        // the solver: a held fly is still at the end (no shaking)
        if (held && c.adhesion)
          check(rms < 1.0, std::string(sex(s)) + " " + p.name + " " + c.name + ": still at the end (rms " +
                               std::to_string(rms) + " mm/s)");
      }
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
      // one foot, along the normal (down from the lid): the force that takes it off; only a
      // foot that is down after the settling is measured
      int down = 0, agree = 0;
      double best_hold = 0.0;
      std::string summary;
      for (int leg = 0; leg < 6; ++leg) {
        settle();
        const auto &foot = b.fly().feet.feet()[static_cast<std::size_t>(leg)];
        const bool measured = foot.touching;
        double pull = 0.0, off = -1.0, hold = foot.force;
        // slowly, as against the leg's damping a fast pull overshoots: 1.5 x the holding
        // force (at least 1 bw) in 300 ms
        const double rate = 1.5 * std::max(foot.force, b.weight) / 300.0 * b.w.m->opt.timestep * 1e3 / time_stretch();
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
          b.pull_pad(foot, pull);
        });
        o << "{\"fly\":\"" << sex(s) << "\",\"test\":\"foot_normal\",\"leg\":\"" << kLegPrefix[leg] << "\",\"ltm\":\""
          << state << "\",\"down\":" << (measured ? "true" : "false") << ",\"flex\":" << foot.flex
          << ",\"hold_bw\":" << hold / b.weight << ",\"pull_off_bw\":" << off / b.weight << "}\n";
        if (!measured)
          continue;
        ++down;
        agree += off > 0.0 && std::fabs(off - hold) < 0.25 * hold;
        best_hold = std::max(best_hold, hold / b.weight);
        char one[80];
        std::snprintf(one, sizeof one, " %s %.2f/%.2f", kLegPrefix[leg], off / b.weight, hold / b.weight);
        summary += one;
      }
      check(down >= 3 && agree == down, std::string(sex(s)) + " foot pull-off equals the holding force, " + state +
                                            " (feet down " + std::to_string(down) + "; pull-off/hold bw:" +
                                            summary + ")");
      if (hz > 0.0)
        check(best_hold > 0.8 * full && best_hold < 1.02 * full,
              std::string(sex(s)) + " full claw flexion reaches the literature value per foot (" +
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
          // Released from a full grip, the claw flexor relaxes with its motor units'
          // deactivation time constant (49 ms real, fly_muscles.hpp, an estimate): the pads
          // are back to their passive hold only after several of them, so that foot gets 10
          // (the relaxed foot and the foot without adhesion 200 ms).
          const double window =
              md == "released" ? 10.0 * activation_kinetics(MnKinetics::intermediate).tau_deact_ms : 200.0;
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
  for (int s = 0; s < 2; ++s) {
    double height[2] = {0, 0};
    for (int on = 0; on < 2; ++on) {
      b.reset(s, poses()[0], on == 1);
      b.ltm_hz = on ? 10.0 : 0.0;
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
      height[on] = b.thorax()[2] / kBodyScale * 1e3;
      const double rms = std::sqrt(v2 / static_cast<double>(n)) / time_stretch() * 1e3;
      const double up = b.w.d->xmat[9 * b.fly().root + 8];
      o << "{\"fly\":\"" << sex(s) << "\",\"adhesion\":" << (on ? "true" : "false") << ",\"thorax_mm\":" << height[on]
        << ",\"stand_mm\":" << b.stand / kBodyScale * 1e3 << ",\"up_z\":" << up << ",\"rms_mm_s\":" << rms
        << ",\"thorax_z_range_mm\":" << (zmax - zmin) / kBodyScale * 1e3 << ",\"deepest_contact_mm\":"
        << deepest / kBodyScale * 1e3 << ",\"max_qacc\":" << acc << ",\"pads\":" << b.pads_on()
        << ",\"feet\":" << feet_json(b.fly()) << "}\n";
      // Upright means not toppled (body axis within 45 degrees of the vertical). The legs are
      // limp, so the tilt is a posture, not a fall: with the feet held where they landed and
      // the claw flexors at 10 Hz the legs fold unevenly and the fly settles pitched about
      // 28 degrees, against about 12 degrees with neither (the feet slide into a splay). Both
      // tilts are printed; the solver's part is the stillness.
      const double tilt_deg = std::acos(std::clamp(up, -1.0, 1.0)) * 180.0 / 3.14159265358979323846;
      check(b.finite() && up > std::sqrt(0.5) && rms < 0.5,
            std::string(sex(s)) + " stands still on the floor, adhesion " + (on ? "on" : "off") + ": rms " +
                std::to_string(rms) + " mm/s, tilt " + std::to_string(tilt_deg) + " deg (up " + std::to_string(up) +
                "), deepest contact " + std::to_string(deepest / kBodyScale * 1e3) + " mm");
    }
    check(std::fabs(height[1] - height[0]) < 0.1, std::string(sex(s)) + " adhesion leaves the stand height: " +
                                                      std::to_string(height[0]) + " -> " + std::to_string(height[1]) + " mm");
  }
}

// What the afferents report on the floor, the wall and the lid (rates in brain Hz over the
// last 0.35 s of fly time of a hold with 10 Hz in the LTM MNs).
void test_senses(Bench &b, const std::string &out) {
  std::ofstream o(out + "/senses.jsonl");
  for (int s = 0; s < 2; ++s) {
    std::map<std::string, std::map<std::string, double>> table;  // pose -> group -> Hz
    std::map<std::string, V> grav;
    for (const Pose &p : poses()) {
      b.reset(s, p, true);
      b.ltm_hz = 10.0;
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

// A muscle-only stepping clip with and without the TiTa/TaTa armature (a physics test, not
// behaviour: no network runs). Each leg's motor neurons get a synthetic alternating-tripod
// spike train (lf, rm, lh against rf, lm, rh; 8 Hz, 40 ms swings, real time): in swing the
// MNs of the coxa promotors and trochanter levators, in stance those of the remotors and
// depressors. An MN's role comes from its muscles' own action at neutral (kMuscles:
// coxa_tip_delta_mm[0] for the coxal muscles, ctr_interior_delta_rad for the trochanteral
// ones); tibial and tarsal muscles get no drive. The armature is a numerical stabiliser (the
// body generator's hinge(), tools/drosophila-body). The reference is the model without it at
// a quarter of the time step (TaTa omega*dt 0.29), the converged solution: with the armature
// (1e-10 kg m^2) at the arena's step the lift-off latency, the swing duration and the joints'
// peak speeds must agree with it. Without the armature at the arena's step (omega*dt 1.15) the
// tarsi chatter; that run is reported, not judged. A foot's contact counts as changed only
// after it has stayed changed for 2 ms of fly time (a swing lasts 40 ms).
// Each run writes walk_<fly>_<adhesion>_<armature>.trace.jsonl (render_trace.py).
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
        const MuscleGeometry &g = kMuscles[spec.muscles[k]];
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
    // this fly's TiTa and TaTa DOFs
    std::vector<int> stab;
    for (int j = 0; j < b.w.m->njnt; ++j) {
      const char *n = mj_id2name(b.w.m, mjOBJ_JOINT, j);
      const std::string name = n ? n : "";
      if (name.rfind(b.fly().prefix, 0) == 0 &&
          (name.size() > 5 && (name.compare(name.size() - 5, 5, "_tita") == 0 || name.compare(name.size() - 5, 5, "_tata") == 0)))
        stab.push_back(b.w.m->jnt_dofadr[j]);
    }
    std::vector<double> model_armature;  // as loaded: the value under test
    for (int dof : stab)
      model_armature.push_back(b.w.m->dof_armature[dof]);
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
      } res[3];
      const double dt0 = b.w.m->opt.timestep;
      // 0: no armature, quarter step (reference); 1: armature (the model); 2: no armature
      for (int v = 0; v < 3; ++v) {
        const bool arm = v == 1;
        b.w.m->opt.timestep = v == 0 ? 0.25 * dt0 : dt0;
        const double armature = arm && !model_armature.empty() ? model_armature[0] : 0.0;
        for (std::size_t k = 0; k < stab.size(); ++k)
          b.w.m->dof_armature[stab[k]] = arm ? model_armature[k] : 0.0;
        mj_setConst(b.w.m, b.w.d);
        b.reset(s, poses()[0], on == 1);
        b.run(settle_ms);
        const double t0 = b.w.now_ms, x0 = b.thorax()[0];
        const std::string tag = std::string(sex(s)) + "_" + (on ? "adhesion" : "no_adhesion") + "_" +
                                (v == 0 ? "no_armature_quarter_step" : arm ? "armature" : "no_armature");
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
        o << "{\"fly\":\"" << sex(s) << "\",\"adhesion\":" << (on ? "true" : "false") << ",\"armature\":" << armature
          << ",\"timestep_ms\":" << b.w.m->opt.timestep * 1e3 << ",\"finite\":" << (b.finite() ? "true" : "false") << ",\"thorax_dx_mm\":" << r.thorax_dx_mm << ",\"legs\":{";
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
      // the armature against the reference: the same steps, timing within 2 ms or 5 %, peaks
      // within 10 %
      const Result &a = res[1], &z = res[0], &c = res[2];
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
        std::snprintf(one, sizeof one, " %s %.1f/%.1f/%.1f", joints[k], a.peak[k], z.peak[k], c.peak[k]);
        detail += one;
        if (z.peak[k] > 0.0)
          worst_peak = std::max(worst_peak, std::fabs(a.peak[k] / z.peak[k] - 1.0));
      }
      int steps_c = 0;
      for (int l = 0; l < 6; ++l)
        steps_c += c.steps[l];
      const std::string what = std::string(sex(s)) + " stepping, adhesion " + (on ? "on" : "off") +
                               ", armature against the quarter-step reference: steps " + std::to_string(steps_a) + "/" +
                               std::to_string(steps_z) + " (no armature at the arena's step: " + std::to_string(steps_c) +
                               "), lift-off latency within " +
                               std::to_string(worst_lat) + " ms, swing duration within " +
                               std::to_string(100.0 * worst_swing) + " %, peak joint speeds within " +
                               std::to_string(100.0 * worst_peak) + " % (rad/s real, armature/reference/no armature:" + detail + ")";
      check(steps_a > 0 && std::abs(steps_a - steps_z) <= 1 && worst_lat <= 2.0 && worst_swing <= 0.05 &&
                worst_peak <= 0.10,
            what);
    }
  }
}

}  // namespace

int main(int argc, char **argv) {
  if (argc < 6) {
    std::printf("usage: foot_adhesion_tests ARENA.xml FEMALE_LABELS MALE_LABELS OUT_DIR hold|pull|step|floor|senses|walk...\n");
    return 2;
  }
  Bench b(argv[1], argv[2], argv[3]);
  const std::string out = argv[4];
  mkdir(out.c_str(), 0755);
  for (int i = 5; i < argc; ++i) {
    const std::string t = argv[i];
    std::printf("== %s\n", t.c_str());
    if (t == "hold")
      test_hold(b, out);
    else if (t == "pull")
      test_pull(b, out);
    else if (t == "step")
      test_step(b, out);
    else if (t == "floor")
      test_floor(b, out);
    else if (t == "senses")
      test_senses(b, out);
    else if (t == "walk")
      test_walk(b, out);
    else if (t.rfind("diag:", 0) == 0)
      test_diag(b, out, t);
    else {
      std::printf("unknown test %s\n", t.c_str());
      return 2;
    }
    std::fflush(stdout);
  }
  std::printf("%d failed checks\n", failures);
  return failures ? 1 : 0;
}
