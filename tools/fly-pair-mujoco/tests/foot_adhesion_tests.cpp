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
// TEST: hold | pull | step | floor | senses (each writes OUT_DIR/<test>.jsonl; hold also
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

  Bench(const std::string &model, const std::string &fl, const std::string &ml) {
    w.eye_ms = 0.0;
    w.load(model);
    w.setup_fly(w.fly[0], "f_", false, fl);
    w.setup_fly(w.fly[1], "m_", true, ml);
    rest.assign(w.d->qpos, w.d->qpos + w.m->nq);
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
        b.reset(s, p, c.adhesion);
        const std::string dir = out + "/" + sex(s) + "_" + p.name + "_" + c.name;
        mkdir(dir.c_str(), 0755);
        Trace trace(b, dir + "/physics_trace.jsonl", std::string(sex(s)) + " " + p.name + " " + c.name, 16);
        const auto each = [&] { trace(b); };
        b.ltm_hz = c.ltm_hz;
        b.tilt(p, each);
        const V p0 = b.thorax();
        const int pads0 = b.pads_on();
        double fell_ms = -1.0, late_speed = 0.0;
        long late = 0;
        const double t0 = b.w.now_ms;
        b.run(1000.0, [&] {
          trace(b);
          const double real = (b.w.now_ms - t0) / time_stretch();
          if (fell_ms < 0.0 && (norm(b.thorax() + p0 * -1.0) > 0.012 || b.off_surface(p.name)))
            fell_ms = real;
          if (real > 700.0) {
            late_speed += b.speed() * b.speed();
            ++late;
          }
        });
        const V d = b.thorax() + p0 * -1.0;
        // drift in fly units: mm and mm/s (model length / 8, speed / sqrt(8))
        const double drift = norm(d) / kBodyScale * 1e3;
        const double rms = std::sqrt(late_speed / std::max(1L, late)) / time_stretch() * 1e3;
        // held: not moved 1.5 mm, no other surface touched, still on the surface
        const bool held = fell_ms < 0.0 && b.finite() && b.pads_on() >= 1;
        o << "{\"fly\":\"" << sex(s) << "\",\"pose\":\"" << p.name << "\",\"case\":\"" << c.name << "\",\"held\":"
          << (held ? "true" : "false") << ",\"pads_at_tilt\":" << pads0 << ",\"pads_end\":" << b.pads_on()
          << ",\"fell_ms\":" << fell_ms << ",\"drift_mm\":" << drift << ",\"late_rms_mm_s\":" << rms
          << ",\"hold_bw\":" << b.hold() << ",\"feet\":" << feet_json(b.fly()) << "}\n";
        o.flush();
        const bool expect = c.adhesion || p.name == "floor";
        check(held == expect, std::string(sex(s)) + " " + p.name + " " + c.name + ": " +
                                  (held ? "holds" : "falls") + " (drift " + std::to_string(drift) + " mm, rms " +
                                  std::to_string(rms) + " mm/s, pads " + std::to_string(b.pads_on()) + ")");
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
        const double rate = 20.0 * b.weight / 100.0 * b.w.m->opt.timestep * 1e3 / time_stretch();  // 20 bw in 100 ms
        b.run(60.0, [&] {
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
        agree += off > 0.0 && std::fabs(off - hold) < 0.35 * hold;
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
      const double rate = 80.0 * b.weight / 200.0 * b.w.m->opt.timestep * 1e3 / time_stretch();
      b.run(200.0, [&] {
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
          b.run(200.0, [&] {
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
      b.run(500.0);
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
      check(b.finite() && up > 0.9 && rms < 0.5,
            std::string(sex(s)) + " stands still on the floor, adhesion " + (on ? "on" : "off") + ": rms " +
                std::to_string(rms) + " mm/s, up " + std::to_string(up) + ", deepest contact " +
                std::to_string(deepest / kBodyScale * 1e3) + " mm");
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
  const auto row = [&] {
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

}  // namespace

int main(int argc, char **argv) {
  if (argc < 6) {
    std::printf("usage: foot_adhesion_tests ARENA.xml FEMALE_LABELS MALE_LABELS OUT_DIR hold|pull|step|floor|senses...\n");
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
