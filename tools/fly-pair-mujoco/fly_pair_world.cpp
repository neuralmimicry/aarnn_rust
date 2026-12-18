// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// MuJoCo world for two biomimetic Drosophila bodies (female BANC body, male CNS body) driven
// in lock-step by two AARNN networks (examples/fly_pair_brains.rs).
//
// The body layer is the Webots fleet controller's own Webots-free code from
// simulation_environment (vendor/se, see vendor/se/SE_COMMIT): the drosophila_mn_muscles_v1
// decoder (FlyMotorMap), Hill-type leg muscles, proboscis muscles, wing motor and
// quasi-steady aerodynamics, the spike drive, and the drosophila_senses_v1 organs
// (FlySenses). Only the I/O is new: this file plays the part of fly_body_io.hpp and
// fly_senses_io.hpp for MuJoCo (joint angles and velocities from qpos/qvel, torques through
// motor actuators, kinematic wing joints posed through qpos, aerodynamic force through
// xfrc_applied, contacts from mjData.contact classified by body, surface chemistry from the
// model's <custom><text name="nm:<body>" data="nm_substances: ..."/> entries).
//
// Protocol (binary, stdin/stdout, one frame = frame_ms of model time):
//   world -> brains: for each fly (female, then male): n_sensory bytes (1 = the afferent
//                    fired since the previous frame)
//   brains -> world: for each fly: n_output bytes (1 = the MN spiked during the frame)
// The world writes the senses of frame k, reads the spikes of frame k, steps frame_ms, and
// writes the senses of frame k + 1.
//
// usage: fly_pair_world MODEL.xml FEMALE_LABELS.json MALE_LABELS.json OUT_DIR FRAMES
//        [--frame-ms 2] [--trace-every 10] [--placement x y yaw x y yaw]

#include <mujoco/mujoco.h>

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iostream>
#include <map>
#include <string>
#include <unistd.h>
#include <unordered_map>
#include <vector>

#include "fly_label_contract.hpp"
#include "fly_muscles.hpp"
#include "fly_proboscis.hpp"
#include "fly_senses.hpp"
#include "fly_song_field.hpp"
#include "fly_wings.hpp"
#include "fly_mn_rate_drive.hpp"

using namespace nm_webots::fly;

namespace {

std::vector<std::string> read_labels(const std::string &path, bool sensory) {
  std::ifstream f(path);
  if (!f) {
    std::cerr << "cannot read " << path << std::endl;
    std::exit(2);
  }
  nlohmann::json doc;
  f >> doc;
  return sensory ? parse_fly_sensory_labels(doc) : parse_fly_output_labels(doc);
}

bool read_exact(int fd, void *buf, std::size_t n) {
  auto *p = static_cast<unsigned char *>(buf);
  while (n > 0) {
    const ssize_t r = ::read(fd, p, n);
    if (r <= 0)
      return false;
    p += r;
    n -= static_cast<std::size_t>(r);
  }
  return true;
}

bool write_exact(int fd, const void *buf, std::size_t n) {
  const auto *p = static_cast<const unsigned char *>(buf);
  while (n > 0) {
    const ssize_t r = ::write(fd, p, n);
    if (r <= 0)
      return false;
    p += r;
    n -= static_cast<std::size_t>(r);
  }
  return true;
}

// x of a world vector in a body frame (MuJoCo xmat: row-major, world = R * local)
void to_local(const mjtNum *r, const double *v, double *out) {
  for (int i = 0; i < 3; ++i)
    out[i] = r[0 * 3 + i] * v[0] + r[1 * 3 + i] * v[1] + r[2 * 3 + i] * v[2];
}

enum class PartKind { leg, head, rostrum, haustellum, lobe, abdomen, thorax };
struct PartRef {
  PartKind kind;
  int leg = -1;
  int index = 0;
};

struct Fly {
  std::string prefix;
  bool male = false;
  std::vector<std::string> out_labels, sens_labels;
  FlyMotorMap map;
  FlyLegMuscles legs;
  FlyProboscisMuscles proboscis;
  FlyWingMuscles wings;
  FlySenses senses;
  FlySpikeDrive drive;      // fleet decoder (--mn-decoder legacy)
  MnRateDrive rate_drive;   // per-spike decoder for the 2 ms loop (default)
  SubstanceTable cuticle;
  const SubstanceTable *cuticle_ptr = nullptr;  // own cuticle entry in body_surface
  // physics steps with any contact on the other fly, and with its cuticle on a tarsus or lobe
  std::uint64_t touch_other_steps = 0, tarsal_taste_other_steps = 0, lobe_taste_other_steps = 0;
  // hearing (fly_song_field.hpp): loudest near-field particle velocity of the other fly's
  // wings at either arista (real mm/s), and steps with it above JO-A/B's low threshold
  double heard_max_mm_s = 0.0;
  std::uint64_t heard_steps = 0;
  // model indices
  int root = -1, head = -1, rostrum = -1, abdomen = -1;
  int free_qpos = -1, free_qvel = -1;
  std::array<int, kDofCount> qadr{}, dadr{}, act{};
  std::array<int, kTarsalJointCount> tata_q{};
  std::unordered_map<int, PartRef> parts;  // body id -> part
  // state
  std::vector<double> q, qdot, torque, exc;
  std::vector<double> qdot_real;
  std::array<double, 6> tata_prev{};
  double head_prev[3] = {0, 0, 0};
  bool started = false;
  WingForce force[2];
  FlySenseInput in;
  std::vector<unsigned char> frame;
  // diagnostics
  std::uint64_t out_spikes = 0, sense_spikes = 0;
  double exc_sum = 0.0;
  std::size_t exc_n = 0;
};

struct Surface {
  SubstanceTable table;
};

// world_diag fields of one fly's hearing (the other fly's wing near field at each arista,
// mm/s and Hz per carrier) and the cVA it smells (dilution-equivalent at each antenna)
struct HearingDiag {
  const Fly &f;
};
std::ostream &operator<<(std::ostream &o, const HearingDiag &h) {
  const FlySenseInput &in = h.f.in;
  const auto cva = static_cast<std::size_t>(kCva);
  // [side][carrier]: the wingbeat fundamental, then its second harmonic
  auto pairs = [&o](const std::array<std::array<double, kSoundCarriers>, 2> &v) {
    o << "[[" << v[0][0] << "," << v[0][1] << "],[" << v[1][0] << "," << v[1][1] << "]]";
  };
  o << ",\"hearing\":{\"mm_s\":";
  pairs(in.sound_mm_s);
  o << ",\"hz\":";
  pairs(in.sound_hz);
  return o << ",\"max_mm_s\":" << h.f.heard_max_mm_s << ",\"steps\":" << h.f.heard_steps
           << "},\"cva\":[" << in.antenna_odour[0].c[cva] << "," << in.antenna_odour[1].c[cva]
           << "]";
}

struct OdourSource {
  int body = -1;
  OdourTable table;
};

class World {
 public:
  mjModel *m = nullptr;
  mjData *d = nullptr;
  Fly fly[2];
  std::unordered_map<int, const SubstanceTable *> body_surface;  // body id -> chemistry
  std::vector<SubstanceTable> tables;
  std::vector<OdourSource> odours;
  std::vector<int> wet;  // body ids of wet surfaces
  double ambient_rh = 0.5;
  double now_ms = 0.0;
  bool legacy_decoder = false;  // --mn-decoder legacy: the fleet's 600 ms spike trace

  int body(const std::string &name) const { return mj_name2id(m, mjOBJ_BODY, name.c_str()); }

  void load(const std::string &xml) {
    char err[1000] = "";
    m = mj_loadXML(xml.c_str(), nullptr, err, sizeof(err));
    if (!m) {
      std::cerr << "MuJoCo load error: " << err << std::endl;
      std::exit(2);
    }
    if (err[0])
      std::cerr << "MuJoCo warning: " << err << std::endl;
    d = mj_makeData(m);
    // surface chemistry and odour sources: <custom><text name="nm:<body>" data="..."/>
    tables.reserve(static_cast<std::size_t>(m->ntext) + 2);
    for (int t = 0; t < m->ntext; ++t) {
      const char *name = m->names + m->name_textadr[t];
      if (std::strncmp(name, "nm:", 3) != 0)
        continue;
      const int b = body(name + 3);
      if (b < 0) {
        std::cerr << "[world] " << name << ": no such body" << std::endl;
        continue;
      }
      const std::string data(m->text_data + m->text_adr[t], static_cast<std::size_t>(m->text_size[t]));
      std::vector<std::string> unknown;
      const SubstanceTable s = parse_substances(data, &unknown);
      const OdourTable o = parse_odours(data, &unknown);
      for (const auto &u : unknown)
        std::cerr << "[world] " << name << ": ignored " << u << std::endl;
      if (s.any) {
        tables.push_back(s);
        mark_subtree(b, &tables.back());
        if (s.c[kWater] >= 0.5)
          wet.push_back(b);
      }
      if (o.any)
        odours.push_back({b, o});
      std::cerr << "[world] surface " << (name + 3) << ": " << data << std::endl;
    }
  }

  // A body and its descendants carry the table (a fly's whole cuticle); a nearer entry wins.
  void mark_subtree(int b, const SubstanceTable *t) {
    for (int i = 0; i < m->nbody; ++i) {
      int p = i;
      while (p > 0 && p != b)
        p = m->body_parentid[p];
      if (p == b && !body_surface.count(i))
        body_surface[i] = t;
    }
  }

  void setup_fly(Fly &f, const std::string &prefix, bool male, const std::string &labels_path) {
    f.prefix = prefix;
    f.male = male;
    f.out_labels = read_labels(labels_path, false);
    f.sens_labels = read_labels(labels_path, true);
    f.map = FlyMotorMap::from_labels(f.out_labels);
    f.legs.configure(f.map, male);
    f.proboscis.configure(f.map, male);
    f.wings.set_sex(male);
    f.wings.configure(f.map);
    f.wings.set_song(true);  // each wing extends and vibrates from its own side's MNs
    f.senses.configure(f.sens_labels, male);
    f.drive.resize(f.out_labels.size());
    f.rate_drive.configure(f.map, male);
    f.q.assign(kDofCount, 0.0);
    f.qdot.assign(kDofCount, 0.0);
    f.torque.assign(kDofCount, 0.0);
    f.qdot_real.assign(kDofCount, 0.0);
    f.exc.assign(f.out_labels.size(), 0.0);
    f.frame.assign(f.sens_labels.size(), 0);
    f.root = body(prefix + "thorax");
    f.head = body(prefix + "head");
    f.rostrum = body(prefix + "rostrum");
    f.abdomen = body(prefix + "abdomen");
    const int fj = mj_name2id(m, mjOBJ_JOINT, (prefix + "root").c_str());
    if (f.root < 0 || f.head < 0 || fj < 0) {
      std::cerr << "[world] " << prefix << ": body not found" << std::endl;
      std::exit(2);
    }
    f.free_qpos = m->jnt_qposadr[fj];
    f.free_qvel = m->jnt_dofadr[fj];
    std::vector<std::string> missing;
    for (int i = 0; i < kDofCount; ++i) {
      const std::string jn = prefix + kDofs[i].motor;
      const int j = mj_name2id(m, mjOBJ_JOINT, jn.c_str());
      const int a = mj_name2id(m, mjOBJ_ACTUATOR, jn.c_str());
      f.qadr[i] = j >= 0 ? m->jnt_qposadr[j] : -1;
      f.dadr[i] = j >= 0 ? m->jnt_dofadr[j] : -1;
      f.act[i] = a;
      if (j < 0 || (a < 0 && !kDofs[i].kinematic))
        missing.push_back(jn);
    }
    for (int i = 0; i < kTarsalJointCount; ++i) {
      std::string s = kTarsalJoints[i].sensor;
      s = prefix + s.substr(0, s.size() - std::strlen("_sensor"));
      const int j = mj_name2id(m, mjOBJ_JOINT, s.c_str());
      f.tata_q[i] = j >= 0 ? m->jnt_qposadr[j] : -1;
      if (j < 0)
        missing.push_back(s);
    }
    if (!missing.empty()) {
      std::cerr << "[world] " << prefix << " missing:";
      for (const auto &s : missing)
        std::cerr << " " << s;
      std::cerr << std::endl;
      std::exit(2);
    }
    const char *segs[kLegSegments] = {"coxa", "femur", "tibia", "tarsus1", "tarsus_distal"};
    for (int leg = 0; leg < 6; ++leg)
      for (int s = 0; s < kLegSegments; ++s)
        add_part(f, std::string(kLegPrefix[leg]) + "_" + segs[s], {PartKind::leg, leg, s});
    add_part(f, "head", {PartKind::head});
    add_part(f, "rostrum", {PartKind::rostrum});
    add_part(f, "haustellum", {PartKind::haustellum});
    add_part(f, "labellum", {PartKind::haustellum});
    add_part(f, "labellum_l", {PartKind::lobe, -1, 0});
    add_part(f, "labellum_r", {PartKind::lobe, -1, 1});
    add_part(f, "abdomen", {PartKind::abdomen});
    add_part(f, "thorax", {PartKind::thorax});
    // own cuticle (the controller never tastes it: no self contacts)
    const auto it = body_surface.find(f.root);
    if (it != body_surface.end()) {
      f.cuticle = *it->second;
      f.cuticle_ptr = it->second;
    }
    std::cerr << "[world] " << prefix << (male ? " male" : " female") << ": outputs "
              << f.out_labels.size() << " (leg " << f.map.leg << ", wing " << f.map.wing
              << ", proboscis " << f.map.proboscis << ", none " << f.map.none << "), sensory "
              << f.sens_labels.size() << " (mapped " << f.senses.mapped() << ", unknown "
              << f.senses.unknown().size() << ", absent " << f.senses.absent().size() << ")"
              << std::endl;
    for (const auto &[reason, outs] : f.map.inert)
      std::cerr << "[world] " << prefix << " inert MNs (" << reason << "): " << outs.size()
                << std::endl;
    for (const auto &[mod, n] : f.senses.modality_counts())
      std::cerr << "[world] " << prefix << " sensory modality " << mod << ": " << n << std::endl;
    for (const auto &u : f.senses.unknown())
      std::cerr << "[world] " << prefix << " unknown sensory label " << u << std::endl;
  }

  void add_part(Fly &f, const std::string &name, PartRef ref) {
    const int b = body(f.prefix + name);
    if (b < 0) {
      std::cerr << "[world] " << f.prefix << name << ": no such body" << std::endl;
      std::exit(2);
    }
    f.parts[b] = ref;
  }

  void place(Fly &f, double x, double y, double yaw) {
    mjtNum *q = d->qpos + f.free_qpos;
    q[0] = x;
    q[1] = y;
    // z keeps the model's stand height
    q[3] = std::cos(0.5 * yaw);
    q[4] = 0.0;
    q[5] = 0.0;
    q[6] = std::sin(0.5 * yaw);
  }

  // One physics step for both flies: muscles, wing pose and aerodynamics, mj_step, senses.
  void step() {
    const double dt_ms = m->opt.timestep * 1e3;
    for (auto &f : fly)
      pre_step(f, dt_ms);
    mj_step(m, d);
    now_ms += dt_ms;
    for (int k = 0; k < 2; ++k)
      gather(fly[k], fly[1 - k], dt_ms);
  }

  void pre_step(Fly &f, double dt_ms) {
    for (int i = 0; i < kDofCount; ++i) {
      f.q[i] = d->qpos[f.qadr[i]] + joint_zero(i);  // anatomical
      f.qdot[i] = d->qvel[f.dadr[i]];                // model rad/s
    }
    if (legacy_decoder)
      f.drive.excitation(now_ms, f.exc);
    else
      f.rate_drive.excitation(now_ms, f.exc);
    for (double e : f.exc)
      f.exc_sum += e;
    f.exc_n += f.exc.size();
    std::fill(f.torque.begin(), f.torque.end(), 0.0);
    f.legs.step(f.exc, f.q.data(), f.qdot.data(), dt_ms, f.torque.data());
    f.proboscis.step(f.exc, dt_ms, f.torque.data());
    for (int i = 0; i < kDofCount; ++i)
      if (f.act[i] >= 0 && !kDofs[i].kinematic)
        d->ctrl[f.act[i]] = f.torque[i];
    f.wings.step(f.exc, dt_ms);
    pose_wings(f);
    apply_aero(f);
  }

  void set_kinematic(int i, const Fly &f, double anatomical) {
    const double v = std::clamp(anatomical, kDofs[i].min_rad, kDofs[i].max_rad) - joint_zero(i);
    d->qpos[f.qadr[i]] = v;
    d->qvel[f.dadr[i]] = 0.0;
  }

  void pose_wings(Fly &f) {
    const double t = f.wings.phase();
    for (int side = 0; side < 2; ++side) {
      const bool right = side == 1;
      const std::string p = right ? "rw_" : "lw_";
      const int s = dof_index(p + "stroke"), dv = dof_index(p + "deviation"),
                pitch = dof_index(p + "pitch");
      const WingEnvelope env = f.wings.envelope(right);
      if (!env.powered || env.vibration) {  // folded, extended or vibrating (song mechanics)
        const WingPose pose = rest_pose(env, folded_wing_pose(right), f.wings.song_phase(right));
        set_kinematic(s, f, pose.stroke);
        set_kinematic(dv, f, pose.deviation);
        set_kinematic(pitch, f, pose.pitch_offset);
        continue;
      }
      const WingPose pose = wing_pose(env, right, f.wings.hover(), t);
      set_kinematic(s, f, pose.stroke);
      set_kinematic(dv, f, pose.deviation);
      set_kinematic(pitch, f, pose.pitch_offset);
    }
  }

  void apply_aero(Fly &f) {
    mjtNum *x = d->xfrc_applied + 6 * f.root;
    std::fill(x, x + 6, 0.0);
    f.force[0] = WingForce{};
    f.force[1] = WingForce{};
    if (!f.wings.flying())
      return;
    const mjtNum *r = d->xmat + 9 * f.root;
    // free-joint qvel: linear velocity in the world frame, angular in the body frame
    const mjtNum *v = d->qvel + f.free_qvel;
    BodyMotion body;
    double lin[3] = {v[0], v[1], v[2]}, lin_local[3];
    to_local(r, lin, lin_local);
    for (int i = 0; i < 3; ++i) {
      body.velocity[i] = lin_local[i];
      body.angular_velocity[i] = v[3 + i];
    }
    const MotorBody &mb = motor_body(f.male);
    for (int side = 0; side < 2; ++side) {
      const bool right = side == 1;
      f.force[side] = wing_force(f.wings.envelope(right), right, f.wings.hover(), body, {}, 32, 4, mb);
      const double *h = right ? mb.wing_hinge_right_real_mm : mb.wing_hinge_left_real_mm;
      const double off[3] = {h[0] * kBodyScale * 1e-3, h[1] * kBodyScale * 1e-3,
                             h[2] * kBodyScale * 1e-3};
      // body frame -> world; force at the hinge, about the body's centre of mass
      double fw[3], mw[3], ow[3];
      for (int i = 0; i < 3; ++i) {
        fw[i] = r[3 * i] * f.force[side].force[0] + r[3 * i + 1] * f.force[side].force[1] +
                r[3 * i + 2] * f.force[side].force[2];
        mw[i] = r[3 * i] * f.force[side].moment[0] + r[3 * i + 1] * f.force[side].moment[1] +
                r[3 * i + 2] * f.force[side].moment[2];
        ow[i] = d->xpos[3 * f.root + i] +
                (r[3 * i] * off[0] + r[3 * i + 1] * off[1] + r[3 * i + 2] * off[2]) -
                d->xipos[3 * f.root + i];
      }
      const double tq[3] = {ow[1] * fw[2] - ow[2] * fw[1], ow[2] * fw[0] - ow[0] * fw[2],
                            ow[0] * fw[1] - ow[1] * fw[0]};
      for (int i = 0; i < 3; ++i) {
        x[i] += fw[i];
        x[3 + i] += mw[i] + tq[i];
      }
    }
  }

  // The physical state the senses transduce (fly_senses_io.hpp for MuJoCo), then update.
  void gather(Fly &f, const Fly &other, double dt_ms) {
    const double stretch = time_stretch();
    FlySenseInput &in = f.in;
    in = FlySenseInput{};
    in.dt_model_ms = dt_ms;
    for (int i = 0; i < kDofCount; ++i) {
      f.q[i] = d->qpos[f.qadr[i]] + joint_zero(i);
      f.qdot[i] = d->qvel[f.dadr[i]];
      f.qdot_real[i] = f.qdot[i] * stretch;
    }
    in.q = f.q.data();
    in.qdot = f.qdot_real.data();
    in.torque = f.torque.data();
    for (int i = 0; i < kTarsalJointCount; ++i) {
      const double v = d->qpos[f.tata_q[i]];
      in.tata[static_cast<std::size_t>(i)] = v;
      in.tata_dot[static_cast<std::size_t>(i)] =
          f.started ? (v - f.tata_prev[static_cast<std::size_t>(i)]) / (dt_ms * 1e-3) * stretch : 0.0;
      f.tata_prev[static_cast<std::size_t>(i)] = v;
    }
    contacts(f, other);
    hearing(f, other);
    motion(f, dt_ms);
    flight(f);
    chemistry_fields(f);
    in.pump = pump(f);
    f.started = true;
    f.senses.update(in);
  }

  // Near-field sound of beating and vibrating wings at this fly's aristae
  // (fly_song_field.hpp): the particle velocity along each receiver's rotation direction
  // (antenna_geometry push) and its carrier. The sources are the other fly's wings in
  // flight or song, and the fly's own wings in song (the own flight beat is the existing
  // JO vibration term); silent unless a wing motor beats or vibrates a wing.
  void hearing(Fly &f, const Fly &other) {
    FlySenseInput &in = f.in;
    std::array<WingSound, 4> src{};
    bool any = false;
    for (int who = 0; who < 2; ++who) {
      const Fly &g = who == 0 ? other : f;
      const mjtNum *ro = d->xmat + 9 * g.root, *po = d->xpos + 3 * g.root;
      const Vec3 origin{po[0] * 1e3 / kBodyScale, po[1] * 1e3 / kBodyScale,
                        po[2] * 1e3 / kBodyScale};
      const double r_g[9] = {ro[0], ro[1], ro[2], ro[3], ro[4], ro[5], ro[6], ro[7], ro[8]};
      for (int side = 0; side < 2; ++side) {
        const bool right = side == 1;
        const WingEnvelope env = g.wings.envelope(right);
        if (who == 1 && !env.vibration)
          continue;
        const WingSound s = wing_sound(env, right, g.wings.hover(), motor_body(g.male));
        if (!s.any())
          continue;
        src[static_cast<std::size_t>(2 * who + side)] = transformed(s, r_g, origin);
        any = true;
      }
    }
    if (!any)
      return;
    const mjtNum *rh = d->xmat + 9 * f.head, *ph = d->xpos + 3 * f.head;
    const double lr = sense_body(f.male).length_ratio;
    double loudest = 0.0;
    for (int side = 0; side < 2; ++side) {
      const auto si = static_cast<std::size_t>(side);
      const double local[3] = {0.48 * lr, (side == 0 ? 0.09 : -0.09) * lr, 0.04 * lr};
      const AntennaGeometry geo = antenna_geometry(side);
      Vec3 at{0, 0, 0}, push{0, 0, 0};
      for (int i = 0; i < 3; ++i) {
        const auto ii = static_cast<std::size_t>(i);
        at[ii] = ph[i] * 1e3 / kBodyScale;
        for (int j = 0; j < 3; ++j) {
          at[ii] += rh[3 * i + j] * local[j];
          push[ii] += rh[3 * i + j] * geo.push[static_cast<std::size_t>(j)];
        }
      }
      hear(src, at, push, in.sound_mm_s[si], in.sound_hz[si]);
      for (double u : in.sound_mm_s[si])
        loudest = std::max(loudest, u);
    }
    f.heard_max_mm_s = std::max(f.heard_max_mm_s, loudest);
    if (loudest >= 0.5)
      ++f.heard_steps;
  }

  void contacts(Fly &f, const Fly &other) {
    FlySenseInput &in = f.in;
    const mjtNum *rt = d->xmat + 9 * f.root, *pt = d->xpos + 3 * f.root;
    auto local_y = [](const mjtNum *r, const mjtNum *t, const mjtNum *p) {
      const double dd[3] = {p[0] - t[0], p[1] - t[1], p[2] - t[2]};
      return r[1] * dd[0] + r[4] * dd[1] + r[7] * dd[2];
    };
    bool touch = false, tarsal = false, lobe_taste = false;
    for (int c = 0; c < d->ncon; ++c) {
      const mjContact &con = d->contact[c];
      if (con.exclude)
        continue;
      for (int side = 0; side < 2; ++side) {
        const int g_self = con.geom[side], g_other = con.geom[1 - side];
        if (g_self < 0 || g_other < 0)
          continue;
        const int b_self = m->geom_bodyid[g_self], b_other = m->geom_bodyid[g_other];
        const auto it = f.parts.find(b_self);
        if (it == f.parts.end())
          continue;
        const auto st = body_surface.find(b_other);
        const SubstanceTable *touched = st == body_surface.end() ? nullptr : st->second;
        const PartRef &ref = it->second;
        const bool on_other = touched && touched == other.cuticle_ptr;
        touch = touch || on_other;
        const mjtNum *p = con.pos;
        switch (ref.kind) {
          case PartKind::thorax:
            in.thorax_contact[local_y(rt, pt, p) < 0.0 ? 1 : 0] = true;
            break;
          case PartKind::leg: {
            const auto leg = static_cast<std::size_t>(ref.leg);
            in.leg_contact[leg][static_cast<std::size_t>(ref.index)] = true;
            if (ref.index == kTarsus1 && touched)
              in.leg_substance[leg][0] = touched;
            if ((ref.index == kTarsus1 || ref.index == kTarsusDistal) && on_other)
              tarsal = true;
            if (ref.index == kTarsusDistal && touched)
              in.leg_substance[leg][1] = touched;
            break;
          }
          case PartKind::head: {
            const double y = local_y(d->xmat + 9 * f.head, d->xpos + 3 * f.head, p) / kBodyScale * 1e3;
            const std::size_t s = y < 0.0 ? 1 : 0;
            if (std::abs(y) > 0.25 * sense_body(f.male).length_ratio)
              in.eye_contact[s] = true;
            else
              in.head_contact[s] = true;
            break;
          }
          case PartKind::rostrum:
          case PartKind::haustellum:
            in.haustellum_contact = true;
            break;
          case PartKind::lobe: {
            const auto lobe = static_cast<std::size_t>(ref.index);
            in.lobe_contact[lobe] = true;
            if (touched)
              in.lobe_substance[lobe] = touched;
            lobe_taste = lobe_taste || on_other;
            break;
          }
          case PartKind::abdomen: {
            const mjtNum *ra = d->xmat + 9 * f.abdomen, *pa = d->xpos + 3 * f.abdomen;
            const double dd[3] = {p[0] - pa[0], p[1] - pa[1], p[2] - pa[2]};
            double local[3];
            to_local(ra, dd, local);
            if (terminalia_point(local, f.male))
              in.terminalia_contact = true;
            else
              in.abdomen_contact[local_y(rt, pt, p) < 0.0 ? 1 : 0] = true;
            break;
          }
        }
      }
    }
    f.touch_other_steps += touch;
    f.tarsal_taste_other_steps += tarsal;
    f.lobe_taste_other_steps += lobe_taste;
  }

  void motion(Fly &f, double dt_ms) {
    const double stretch = time_stretch();
    FlySenseInput &in = f.in;
    const mjtNum *w = d->qvel + f.free_qvel + 3;  // body-frame angular velocity
    for (int i = 0; i < 3; ++i)
      in.omega_body[static_cast<std::size_t>(i)] = w[i] * stretch;
    const mjtNum *rh = d->xmat + 9 * f.head, *ph = d->xpos + 3 * f.head;
    const double down[3] = {0.0, 0.0, -1.0};
    double g[3], vel[3], a[3];
    to_local(rh, down, g);
    for (int i = 0; i < 3; ++i)
      vel[i] = f.started ? (ph[i] - f.head_prev[i]) / (dt_ms * 1e-3) : 0.0;
    to_local(rh, vel, a);
    for (int i = 0; i < 3; ++i) {
      in.gravity_head[static_cast<std::size_t>(i)] = g[i];
      in.air_head[static_cast<std::size_t>(i)] = -a[i] / stretch;  // still air
      f.head_prev[i] = ph[i];
    }
  }

  void flight(Fly &f) {
    FlySenseInput &in = f.in;
    const auto &wings = f.wings;
    in.beating = wings.flying();
    in.wing_power = std::clamp(wings.power(), 0.0, 1.0);
    const double weight = body_weight_model_n(f.male);
    const double amp = wings.hover().amplitude_deg * kSensePi / 180.0;
    for (int side = 0; side < 2; ++side) {
      const WingEnvelope env = wings.envelope(side == 1);
      if (env.powered && env.frequency_hz > 0.0)
        in.wingbeat_hz = env.frequency_hz;
      in.wing_amplitude[static_cast<std::size_t>(side)] =
          env.powered ? (env.ventral_rad + env.dorsal_rad) / std::max(1e-6, amp) : 0.0;
      const auto &fv = f.force[side].force;
      in.wing_load_bw[static_cast<std::size_t>(side)] =
          std::sqrt(fv[0] * fv[0] + fv[1] * fv[1] + fv[2] * fv[2]) / weight;
    }
  }

  void chemistry_fields(Fly &f) {
    FlySenseInput &in = f.in;
    in.humidity = {ambient_rh, ambient_rh};
    if (odours.empty() && wet.empty())
      return;
    const mjtNum *rh = d->xmat + 9 * f.head, *ph = d->xpos + 3 * f.head;
    const double lr = sense_body(f.male).length_ratio;
    const double ant[3] = {0.48 * lr, 0.09 * lr, 0.04 * lr};
    std::array<std::array<double, 3>, 2> antenna{}, palp{};
    const mjtNum *pr = f.rostrum >= 0 ? d->xpos + 3 * f.rostrum : ph;
    for (int side = 0; side < 2; ++side) {
      const double local[3] = {ant[0], side == 0 ? ant[1] : -ant[1], ant[2]};
      for (int i = 0; i < 3; ++i) {
        double w = 0.0;
        for (int j = 0; j < 3; ++j)
          w += rh[i * 3 + j] * local[j] * kBodyScale * 1e-3;
        antenna[static_cast<std::size_t>(side)][static_cast<std::size_t>(i)] = ph[i] + w;
        palp[static_cast<std::size_t>(side)][static_cast<std::size_t>(i)] =
            pr[i] + (side == 0 ? 1.0 : -1.0) * rh[i * 3 + 1] * 0.08 * lr * kBodyScale * 1e-3;
      }
    }
    auto real_mm = [](const std::array<double, 3> &a, const mjtNum *b) {
      const double dx = a[0] - b[0], dy = a[1] - b[1], dz = a[2] - b[2];
      return std::sqrt(dx * dx + dy * dy + dz * dz) / kBodyScale * 1e3;
    };
    for (const auto &src : odours) {
      const mjtNum *ps = d->xipos + 3 * src.body;  // emitted about the body's centre of mass
      for (int side = 0; side < 2; ++side) {
        const double ra = std::max(1.0, real_mm(antenna[static_cast<std::size_t>(side)], ps));
        const double rp = std::max(1.0, real_mm(palp[static_cast<std::size_t>(side)], ps));
        for (int o = 0; o < kOdourCount; ++o) {
          in.antenna_odour[static_cast<std::size_t>(side)].c[static_cast<std::size_t>(o)] +=
              src.table.c[static_cast<std::size_t>(o)] / ra;
          in.palp_odour[static_cast<std::size_t>(side)].c[static_cast<std::size_t>(o)] +=
              src.table.c[static_cast<std::size_t>(o)] / rp;
        }
        in.antenna_odour[static_cast<std::size_t>(side)].any = true;
        in.palp_odour[static_cast<std::size_t>(side)].any = true;
      }
    }
    for (int b : wet) {
      const mjtNum *ps = d->xpos + 3 * b;
      for (int side = 0; side < 2; ++side) {
        const double r = std::max(0.5, real_mm(antenna[static_cast<std::size_t>(side)], ps));
        auto &h = in.humidity[static_cast<std::size_t>(side)];
        h = std::min(1.0, h + (1.0 - ambient_rh) * 0.5 / r);
      }
    }
  }

  static double pump(const Fly &f) {
    double a = 0.0;
    for (const auto &unit : f.proboscis.units()) {
      if (unit.cls < 0)
        continue;
      const std::string name = kProboscisMuscles[static_cast<std::size_t>(unit.cls)].name;
      if (name == "MN11D" || name == "MN11V" || name == "MN12D" || name == "MN12V")
        a = std::max(a, f.proboscis.activation(static_cast<std::size_t>(unit.output)));
    }
    return a;
  }
};

}  // namespace

int main(int argc, char **argv) {
  if (argc < 6) {
    std::cerr << "usage: fly_pair_world MODEL.xml FEMALE_LABELS.json MALE_LABELS.json OUT_DIR FRAMES "
                 "[--frame-ms 2] [--trace-every 10] [--mn-decoder rate|legacy] "
                 "[--placement xf yf yawf xm ym yawm]"
              << std::endl;
    return 2;
  }
  const std::string model = argv[1], out_dir = argv[4];
  const long frames = std::atol(argv[5]);
  double frame_ms = 2.0;
  int trace_every = 10;
  double place[6] = {0.0, 0.0, 0.0, -0.03, 0.0, 0.0};
  bool legacy = false;
  for (int i = 6; i < argc; ++i) {
    const std::string a = argv[i];
    if (a == "--frame-ms" && i + 1 < argc)
      frame_ms = std::atof(argv[++i]);
    else if (a == "--trace-every" && i + 1 < argc)
      trace_every = std::atoi(argv[++i]);
    else if (a == "--mn-decoder" && i + 1 < argc)
      legacy = std::string(argv[++i]) == "legacy";
    else if (a == "--placement" && i + 6 < argc)
      for (double &p : place)
        p = std::atof(argv[++i]);
  }
  World w;
  w.legacy_decoder = legacy;
  w.load(model);
  w.setup_fly(w.fly[0], "f_", false, argv[2]);
  w.setup_fly(w.fly[1], "m_", true, argv[3]);
  w.place(w.fly[0], place[0], place[1], place[2]);
  w.place(w.fly[1], place[3], place[4], place[5]);
  mj_forward(w.m, w.d);
  const int sub = std::max(1, static_cast<int>(std::lround(frame_ms / (w.m->opt.timestep * 1e3))));
  std::cerr << "[world] MN decoder: "
            << (legacy ? "legacy (600 ms trace, 3 spikes = full)"
                       : "per spike (full at 20 Hz power, 2x wingbeat steering, 100 Hz other)")
            << std::endl;
  std::cerr << "[world] timestep " << w.m->opt.timestep * 1e3 << " ms, " << sub
            << " physics steps per " << frame_ms << " ms frame, " << frames << " frames, nq "
            << w.m->nq << std::endl;

  std::ofstream trace(out_dir + "/physics_trace.jsonl");
  std::ofstream diag(out_dir + "/world_diag.jsonl");
  // Wing joints (stroke, deviation, pitch; left then right) of each fly in qpos: while a
  // fly beats its wings the trace also carries their pose at every physics step of the
  // frame ("wing_qpos"), so a renderer can integrate the beat over its shutter.
  std::array<std::array<int, 6>, 2> wing_qpos{};
  for (int f = 0; f < 2; ++f) {
    int n = 0;
    for (const char *side : {"lw_", "rw_"})
      for (const char *dof : {"stroke", "deviation", "pitch"})
        wing_qpos[f][n++] = w.fly[f].qadr[dof_index(std::string(side) + dof)];
  }
  trace << "{\"schema\":\"fly-pair-physics-v2\",\"model\":\"" << model << "\",\"nq\":" << w.m->nq
        << ",\"timestep_ms\":" << w.m->opt.timestep * 1e3 << ",\"frame_ms\":" << frame_ms
        << ",\"trace_every_frames\":" << trace_every << ",\"wing_qpos_index\":[";
  for (int f = 0; f < 2; ++f) {
    trace << (f ? ",[" : "[");
    for (int i = 0; i < 6; ++i)
      trace << (i ? "," : "") << wing_qpos[f][i];
    trace << "]";
  }
  trace << "]}\n";
  trace.precision(9);
  std::array<std::vector<double>, 2> wing_steps;
  auto write_trace = [&](long k) {
    trace << "{\"frame\":" << k << ",\"time_s\":" << w.now_ms * 1e-3 << ",\"qpos\":[";
    for (int i = 0; i < w.m->nq; ++i)
      trace << (i ? "," : "") << w.d->qpos[i];
    trace << "]";
    // per fly: wings beating, and which legs (bit per leg, lf lm lh rf rm rh order of
    // the senses) touch anything
    trace << ",\"flying\":[" << w.fly[0].wings.flying() << "," << w.fly[1].wings.flying()
          << "],\"legs\":[";
    for (int f = 0; f < 2; ++f) {
      int mask = 0;
      for (std::size_t leg = 0; leg < w.fly[f].in.leg_contact.size(); ++leg)
        for (bool b : w.fly[f].in.leg_contact[leg])
          if (b)
            mask |= 1 << leg;
      trace << (f ? "," : "") << mask;
    }
    trace << "]";
    if (!wing_steps[0].empty() || !wing_steps[1].empty()) {
      trace << ",\"wing_qpos\":[";
      for (int f = 0; f < 2; ++f) {
        trace << (f ? ",[" : "[");
        for (std::size_t i = 0; i < wing_steps[f].size(); ++i)
          trace << (i ? "," : "") << wing_steps[f][i];
        trace << "]";
      }
      trace << "]";
    }
    trace << "}\n";
  };
  const std::size_t ns[2] = {w.fly[0].sens_labels.size(), w.fly[1].sens_labels.size()};
  const std::size_t no[2] = {w.fly[0].out_labels.size(), w.fly[1].out_labels.size()};
  std::vector<unsigned char> out_buf(no[0] + no[1]), sens_buf(ns[0] + ns[1]);
  // initial senses: one physics step's worth of transduction from rest
  for (int k = 0; k < 2; ++k)
    w.gather(w.fly[k], w.fly[1 - k], w.m->opt.timestep * 1e3);
  write_trace(0);
  for (long k = 0; k < frames; ++k) {
    for (int f = 0; f < 2; ++f) {
      w.fly[f].senses.take(w.fly[f].frame);
      for (unsigned char b : w.fly[f].frame)
        w.fly[f].sense_spikes += b;
      std::copy(w.fly[f].frame.begin(), w.fly[f].frame.end(),
                sens_buf.begin() + (f == 0 ? 0 : static_cast<long>(ns[0])));
    }
    if (!write_exact(1, sens_buf.data(), sens_buf.size()))
      break;
    if (!read_exact(0, out_buf.data(), out_buf.size()))
      break;
    for (int f = 0; f < 2; ++f) {
      const std::size_t base = f == 0 ? 0 : no[0];
      for (std::size_t o = 0; o < no[f]; ++o)
        if (out_buf[base + o]) {
          w.fly[f].drive.spike(o, w.now_ms);
          w.fly[f].rate_drive.spike(o, w.now_ms);
          ++w.fly[f].out_spikes;
        }
    }
    wing_steps[0].clear();
    wing_steps[1].clear();
    for (int s = 0; s < sub; ++s) {
      w.step();
      for (int f = 0; f < 2; ++f)
        if (w.fly[f].wings.flying() || w.fly[f].wings.vibrating())
          for (int i : wing_qpos[f])
            wing_steps[f].push_back(w.d->qpos[i]);
    }
    if ((k + 1) % trace_every == 0)
      write_trace(k + 1);
    if ((k + 1) % 250 == 0) {
      diag << "{\"frame\":" << k + 1 << ",\"time_s\":" << w.now_ms * 1e-3 << ",\"ncon\":" << w.d->ncon;
      for (int f = 0; f < 2; ++f) {
        const Fly &fl = w.fly[f];
        const mjtNum *p = w.d->xpos + 3 * fl.root;
        const mjtNum *r = w.d->xmat + 9 * fl.root;
        double tq = 0.0;
        for (double t : fl.torque)
          tq += std::fabs(t);
        int legc = 0;
        for (const auto &leg : fl.in.leg_contact)
          for (bool b : leg)
            legc += b;
        diag << ",\"" << (f ? "male" : "female") << "\":{\"pos\":[" << p[0] << "," << p[1] << "," << p[2]
             << "],\"up_z\":" << r[8] << ",\"out_spikes\":" << fl.out_spikes
             << ",\"sense_spikes\":" << fl.sense_spikes << ",\"mean_exc\":"
             << (fl.exc_n ? fl.exc_sum / static_cast<double>(fl.exc_n) : 0.0)
             << ",\"abs_torque\":" << tq << ",\"leg_contacts\":" << legc
             << ",\"lobe\":[" << fl.in.lobe_contact[0] << "," << fl.in.lobe_contact[1] << "]"
             << ",\"flying\":" << fl.wings.flying() << ",\"pump\":" << fl.in.pump
             << ",\"touch_other_steps\":" << fl.touch_other_steps
             << ",\"tarsal_taste_other_steps\":" << fl.tarsal_taste_other_steps
             << ",\"lobe_taste_other_steps\":" << fl.lobe_taste_other_steps << HearingDiag{fl}
             << "}";
      }
      diag << "}\n";
      diag.flush();
      trace.flush();
      for (auto &fl : w.fly) {
        fl.exc_sum = 0.0;
        fl.exc_n = 0;
      }
    }
    for (double v : {w.d->qpos[w.fly[0].free_qpos + 2], w.d->qpos[w.fly[1].free_qpos + 2]})
      if (!std::isfinite(v)) {
        std::cerr << "[world] non-finite state at frame " << k << std::endl;
        return 3;
      }
  }
  std::cerr << "[world] done at " << w.now_ms * 1e-3 << " s" << std::endl;
  mj_deleteData(w.d);
  mj_deleteModel(w.m);
  return 0;
}
