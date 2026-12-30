// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Motor contract drosophila_mn_muscles_v1 of the DrosophilaMelanogaster body (milestone M2
// of aarnn_rust docs/execplans/biomimetic-drosophila.md).
//
// Every network output is identified by its label, never by output index or a hash. The M4
// networks label each motor neuron (MN) MN:<type>[:<class>]:<L|R|U>:<id> (BANC v888 root
// ids for the female, short male CNS v1.0 ids for the male), and fly_data/mn_outputs_*.csv
// (compiled into kMnOutputs; one table for both sexes, labels are unique across them) give
// each MN's side, muscle, DOFs and musculoskeletal units (M7, D58). The M2 network's labels
// (dros_o_005_720575941493231536) are matched by root id against fly_data/mn_joint_map.csv.
// A resolved MN drives the muscle it innervates in the fly:
//   - leg MNs: a Hill-type muscle of the musculoskeletal front-leg model (Ozdil et al.
//     2026; fly_body_tables.hpp) on that MN's own leg, with the moment arms in the leg's
//     own joint coordinates (fly_muscles.hpp);
//   - wing MNs: the stroke envelope of that side's wing (fly_wings.hpp);
//   - proboscis MNs: the proboscis joints (fly_proboscis.hpp, M1c).
// Descending neurons (DNs) and every other output drive no muscle: in the fly they act
// through the ventral nerve cord, which the network gains in M4. An MN of unresolved side
// (U), and one whose muscle has no joint action table yet (neck, abdomen, femur reductor,
// unknown leg muscles), stays inert; FlyMotorMap lists them by reason so the controller
// logs them once.
//
// Population coding (D58): all MNs of one muscle on one leg share that muscle's peak force,
// equally except the fast/slow tibia extensor pair (FETi 9 : SETi 1, Azevedo et al. 2020)
// and the tibia flexor, whose fast, intermediate and slow classes each get their own share
// (FlexorClass, local change), so the force rises with the number of MNs recruited and
// their rates and never exceeds the muscle's own peak force (fly_muscles.hpp; the flexor's
// peak is calibrated to Azevedo et al. 2020's measured front tibia force, and scaled by
// femur geometry on the middle and hind legs). Proboscis classes divide one side's drive by
// the MNs of that class on that side in the network.
//
// Side mirroring is part of the table: an MN's action is the left-front musculoskeletal
// muscle moved to the MN's leg, and each DOF carries a mirror sign derived from the body's
// joint axes (right axes are the axial-vector mirror images of the left ones, so the sign
// is +1 for this body; tests fail if the generator ever changes that). There is no
// command-flip for right legs.
//
// Header only and Webots-free so the tables can be tested without a simulator.

#include <algorithm>
#include <array>
#include <cctype>
#include <cmath>
#include <cstring>
#include <map>
#include <string>
#include <tuple>
#include <vector>

#include "fly_body_tables.hpp"

namespace nm_webots::fly {

inline constexpr const char *kFlyBioMotorContract = "drosophila_mn_muscles_v1";
inline constexpr const char *kFlyBioProtoName = "DrosophilaMelanogaster";

// Froude scaling of the body (decision D3): time runs sqrt(S) slower, torques scale S^4.
inline double time_stretch() { return std::sqrt(kBodyScale); }
inline double torque_scale() { return std::pow(kBodyScale, 4.0); }

enum class Leg : int { lf = 0, lm, lh, rf, rm, rh, count };
inline constexpr const char *kLegPrefix[6] = {"lf", "lm", "lh", "rf", "rm", "rh"};
inline bool leg_is_right(Leg leg) { return static_cast<int>(leg) >= 3; }
// The same leg on the other side (lf <-> rf); Leg::count stays.
inline Leg mirror_leg(Leg leg) {
  const int i = static_cast<int>(leg);
  return i < 3 ? static_cast<Leg>(i + 3) : (i < 6 ? static_cast<Leg>(i - 3) : Leg::count);
}

enum class Effector { none, leg_muscle, wing, proboscis };

// Motor-unit kinetics of leg MNs (fly_muscles.hpp gives the constants and sources).
enum class MnKinetics { slow, intermediate, fast };

inline const char *kinetics_name(MnKinetics k) {
  switch (k) {
    case MnKinetics::slow: return "slow";
    case MnKinetics::intermediate: return "intermediate";
    case MnKinetics::fast: return "fast";
  }
  return "?";
}

// ---------------------------------------------------------------------------------------
// Flight muscles (per side). Effects on the stroke envelope at full activation, relative to
// the class's hover activation (tonic muscles fire through straight flight, so silence moves
// the wing away from hover in the opposite direction). Signs from the sources listed;
// magnitudes are estimates scaled to the 10-20 deg amplitude changes of tethered turns
// (Lindsay et al. 2017). Power and tension act through fly_wings.hpp.
enum class FlightGroup { power, steering, tension };

struct FlightMuscleClass {
  const char *name;           // canonical class (BANC/maleCNS spelling in `aliases`)
  const char *aliases;        // space-separated cell-type spellings that select the class
  FlightGroup group;
  bool tonic;
  double hover_activation;    // activation at hover (tonic 0.5, phasic 0)
  double d_amp_ventral_deg;   // ventral (front) stroke reversal moves forward (+)
  double d_amp_dorsal_deg;    // dorsal (rear) stroke reversal moves back (+)
  double d_dev_ventral_deg;   // deviation above the stroke plane at ventral reversal
  double d_dev_dorsal_deg;    // deviation above the stroke plane at dorsal reversal
  double d_aoa_down_deg;      // mid-downstroke angle of attack
  double d_aoa_up_deg;        // mid-upstroke angle of attack
  double d_rotation_cycles;   // wing rotation timing, + = advanced (fraction of a cycle)
  double d_frequency_frac;    // wingbeat frequency (tension muscles; thoracic stiffness)
  const char *source;
  const char *confidence;
};

inline constexpr std::array<FlightMuscleClass, 18> kFlightMuscles{{
    // Power: asynchronous, stretch-activated; MN rate sets power, not the beat (fly_wings.hpp).
    {"DLM", "DLM DLMn DLMn_a DLMn_b DLMn_c DLMn_d DLMn_e DLMn_f DLM_MN", FlightGroup::power,
     true, 0.25, 0, 0, 0, 0, 0, 0, 0, 0,
     "Gordon & Dickinson 2006 PNAS 103:4311 (rate 3->9 Hz gives 1.7x power; tau 0.44/1.79 s)",
     "power law verified; per-class split DLM/DVM not modelled"},
    {"DVM", "DVM DVMn DVMn_1 DVMn_2 DVMn_3 DVMn1 DVMn2 DVMn3 DVM_MN", FlightGroup::power, true,
     0.25, 0, 0, 0, 0, 0, 0, 0, 0, "Gordon & Dickinson 2006 PNAS", "as DLM"},
    // Basalar.
    {"b1", "b1 b1_MN", FlightGroup::steering, true, 0.5, 8, 0, 2, 0, 0, 0, 0.02, 0,
     "Tu & Dickinson 1996 (phase advance -> larger amplitude); Melis 2023 thesis",
     "sign verified, magnitude estimated"},
    {"b2", "b2 b2_MN", FlightGroup::steering, false, 0.0, 15, 0, 3, 0, 0, 0, 0.02, 0,
     "Heide & Gotz 1996 JEB; Lindsay et al. 2017 Curr Biol 27:345 (outer wing of a turn)",
     "sign verified, magnitude estimated"},
    {"b3", "b3 b3_MN", FlightGroup::steering, true, 0.5, -4, -4, -2, -2, 5, 0, 0, 0,
     "Melis 2023 (b3 group lowers amplitude, deviation, downstroke pitch); Cheong et al. eLife",
     "model inference"},
    // First axillary.
    {"i1", "i1 i1_MN I1", FlightGroup::steering, false, 0.0, -10, 0, 0, 0, 0, 0, 0, 0,
     "Balint & Dickinson 2001; Lindsay et al. 2017 (inner wing of a turn)", "sign verified"},
    {"i2", "i2 i2_MN I2", FlightGroup::steering, true, 0.5, -2, -2, -3, 0, 0, 0, 0, 0,
     "Melis 2023 (b3 group; lowers ventral deviation); Lindsay et al. 2017 (tonic)",
     "model inference; mn_joint_map flags the i2 sign as 'check'"},
    // Third axillary (Drosophila has iii1, iii3, iii4; there is no iii2: Lindsay 2017).
    {"iii1", "iii1 iii1_MN III1", FlightGroup::steering, false, 0.0, 0, 0, 0, -3, 0, 0, 0, 0,
     "Lindsay et al. 2017; Melis 2023 (also wing unfolding and folding)", "few data"},
    {"iii3", "iii3 iii3_MN III3", FlightGroup::steering, true, 0.5, 6, 0, 2, 0, 0, 0, 0.02, 0,
     "Lindsay et al. 2017 supplement (tracks same-side amplitude); Melis 2023",
     "sign verified"},
    {"iii4", "iii4 iii4_MN III4", FlightGroup::steering, false, 0.0, 4, 4, 2, 2, 0, 0, 0, 0,
     "Melis 2023 (as 'iii2'); Lindsay et al. 2017 (phasic)", "model inference; tonic in Melis"},
    // Fourth axillary (hg1-4; FANC/BANC iv1-4, matched by number: assumed).
    {"hg1", "hg1 hg1_MN iv1 iv1_MN", FlightGroup::steering, false, 0.0, -4, -4, -2, -2, 3, 3,
     0, 0, "Melis 2023; Lindsay et al. 2017 (inner wing)", "model inference"},
    {"hg2", "hg2 hg2_MN iv2 iv2_MN", FlightGroup::steering, false, 0.0, -2, -2, -1, -1, 2, 2,
     0, 0, "Melis 2023", "model inference"},
    {"hg3", "hg3 hg3_MN iv3 iv3_MN", FlightGroup::steering, false, 0.0, 10, 0, 3, 0, 0, -5,
     0.03, 0, "Melis 2023 (strongest ventral amplitude increase); Lindsay et al. 2017",
     "model inference"},
    {"hg4", "hg4 hg4_MN iv4 iv4_MN", FlightGroup::steering, true, 0.5, -4, -2, 0, 0, 0, 0, 0,
     0, "Lindsay et al. 2017 supplement (activity opposite to same-side amplitude)",
     "CONFLICT: Melis 2023 model has the opposite sign"},
    // Tension (pleurosternal, tergopleural): thoracic stiffness -> wingbeat frequency.
    {"ps1", "ps1 PS1 ps1_MN PSn_u MNwm36", FlightGroup::tension, false, 0.0, 0, 0, 0, 0, 0,
     0, 0, 0.08, "Nachtigall & Wilson 1967 (Calliphora); Dickinson & Tu 1997",
     "sign recalled, unverified for Drosophila; magnitude estimated"},
    {"ps2", "ps2 PS2 ps2_MN", FlightGroup::tension, false, 0.0, 0, 0, 0, 0, 0, 0, 0, 0.05,
     "as ps1", "as ps1"},
    {"tp1", "tp1 tp1_MN", FlightGroup::tension, false, 0.0, 0, 0, 0, 0, 0, 0, 0, 0.04,
     "Dickinson & Tu 1997; Cheong et al. (thoracic stiffness)", "sign unverified"},
    {"tp2", "tp2 tp2_MN tpn", FlightGroup::tension, false, 0.0, 0, 0, 0, 0, 0, 0, 0, 0.04,
     "as tp1", "sign unverified"},
}};

inline int flight_class_index(const std::string &name) {
  for (std::size_t i = 0; i < kFlightMuscles.size(); ++i)
    if (name == kFlightMuscles[i].name)
      return static_cast<int>(i);
  return -1;
}

// ---------------------------------------------------------------------------------------
// Proboscis MNs (McKellar et al. 2020 eLife 9:e54978, Tables 1 and 3; cibarial pump from
// Manzo et al. 2012 PNAS 109:6307). The positioning classes drive the M1c proboscis joints
// (fly_proboscis.hpp); the pump and salivary classes wait for the M3b body model. Sugar
// GRNs drive MN9 (and MN6, MN8, MN11) in Shiu et al. 2024 Nature.
struct ProboscisMuscleClass {
  const char *name;
  const char *aliases;  // BANC v888 cell types and McKellar names
  const char *muscle;
  const char *action;    // McKellar et al. 2020 unless marked
  const char *joint;     // the M1c joint or pump it will drive
  const char *conflict;  // where Schwarz et al. 2017 differs ("" = agrees or untested)
  const char *confidence;
  bool in_banc;          // false: the class has no BANC v888 neuron
};

// Proboscis and pharynx MNs (the positioning classes move the M1c proboscis joints; M4
// imports the MNs). Source: the taste/feeding evidence record
// docs/research/drosophila-taste-feeding-2026-12-14/proboscis_mn.csv (McKellar et al. 2020
// eLife; Schwarz et al. 2017 eLife; Gordon & Scott 2009; Shiu et al. 2024 Nature; BANC v888).
inline constexpr std::array<ProboscisMuscleClass, 18> kProboscisMuscles{{
    {"MN1", "MN1 mn1", "muscle 1 (lateral labial adductor / retractor of rostrum)",
     "rostrum retraction and haustellum flexion", "rostrum",
     "Schwarz: proboscis retraction (inferred from anatomy)", "medium-high", true},
    {"MN2D", "MN2D MN2Da MN2Db mn2D", "muscle 2D (maxillary retractor); BANC splits 2Da/2Db",
     "accessory rostrum retraction from the extended position", "rostrum",
     "CONFLICT: Schwarz 'MN2' = haustellum extension toward the activated side", "medium",
     true},
    {"MN2V", "MN2V mn2V", "muscle 2V", "accessory rostrum retraction from rest", "rostrum", "",
     "medium-high", true},
    {"MN3", "MN3 MN3L MN3M mn3", "muscle 3 (flexor of labrum); BANC splits 3L/3M",
     "haustellum flexion", "haustellum", "", "medium-high", true},
    {"MN4", "MN4 MN4a MN4b mn4", "muscle 4 (maxillary muscle); BANC splits 4a/4b",
     "haustellum extension (also from rest)", "haustellum",
     "CONFLICT: Schwarz assigns haustellum extension to MN2", "medium-high", true},
    {"MN5", "MN5 mn5", "muscle 5 (labral compressor)", "pharynx / ingestion (not tested)",
     "pharynx", "", "low", true},
    {"MN6", "MN6 mn6", "muscle 6 (palpal muscle / retractor of paraphysis)",
     "labellar extension", "labellum", "", "high", true},
    {"MN7", "MN7 mn7", "muscle 7 (palpal muscle / retractor of furca)",
     "labellar abduction (lobes open)", "labellum",
     "CONFLICT: Schwarz found no role for MN7 and assigns labellar spreading to MN8", "medium",
     true},
    {"MN8", "MN8 mn8", "muscle 8 (transverse labial muscle)",
     "not a positioning muscle (McKellar)", "labellum",
     "CONFLICT: Schwarz: potential labellar spreading", "medium-low", true},
    {"MN9", "MN9 mn9",
     "muscle 9 (lateral pharyngeal muscle / protractor of fulcrum, 'protractor of rostrum')",
     "rostrum protraction (lift, PER) and haustellum extension; necessary and sufficient",
     "rostrum", "", "high", true},
    {"MN10", "MN10 mn10", "muscle 10 (median pharyngeal muscle)", "pharyngeal (not tested)",
     "pharynx", "", "low", true},
    {"MN11D", "MN11D mn11D MN11", "muscle 11 (dorsal pharyngeal dilator)",
     "swallowing (tentative); pumps only together with MN12", "cibarium", "", "medium", true},
    {"MN11V", "MN11V mn11V", "muscle 11v in BANC (McKellar Table 1 may put it on muscle 12)",
     "cibarial pump (filling)", "cibarium", "", "low (muscle assignment unclear)", true},
    {"MN12D", "MN12D mn12D MN12", "muscle 12 (cibarial muscle / ventral pharyngeal dilator)",
     "cibarial pump filling (dilation), about 6 Hz with MN11", "cibarium", "", "medium", true},
    {"MN12V", "MN12V mn12V", "muscle 12 (McKellar)", "cibarial pump", "cibarium",
     "absent in BANC v888: no neuron to wire", "low", false},
    {"MN13", "MN13 mn13", "muscle 13 (dorsal salivary muscle)",
     "salivary valve opening (predicted, untested)", "salivary duct", "", "low", true},
    {"MNx", "MNx01 MNx02 MNx03 MNx04 MNx05", "pharyngeal or proboscis MN, no muscle assigned",
     "unknown", "pharynx", "", "n/a", true},
    {"CEM", "CEM", "crop entry muscle (BANC annotation only)", "crop entry", "crop", "", "n/a",
     true},
}};

// ---------------------------------------------------------------------------------------
// Leg muscle identity: BANC peripheral target -> musculoskeletal muscle-tendon unit(s).
struct LegMuscleMap {
  const char *peripheral_target;
  const char *muscles[2];     // musculoskeletal heads driven together
  const char *action;         // anatomical action of the MN
  int anatomical_mn_count;    // MNs innervating the muscle in T1 (0 = unknown)
  const char *count_source;
};

inline constexpr std::array<LegMuscleMap, 5> kLegMuscleMap{{
    {"tibia_extensor_muscle", {"LFTibia_extensor_93932", nullptr}, "FTi extension", 2,
     "FANC (Azevedo et al. 2024) Suppl. Table 1: FETi + SETi"},
    {"trochanter_extensor_muscle", {"LFF_trochanter_extensor", nullptr},
     "CTr extension (femur depression)", 2, "FANC Suppl. Table 1"},
    {"sternotrochanter_extensor_muscle",
     {"LFF_sterno-tergo-trochanter_extensor_a", "LFF_sterno-tergo-trochanter_extensor_b"},
     "CTr extension (femur depression)", 2, "FANC Suppl. Table 1"},
    {"sternal_anterior_rotator_muscle", {"LFC_sternal_anterior_rotator", nullptr},
     "ThC anterior rotation", 0, "unknown: shared equally (assumed 2)"},
    {"pleural_remotor_and_abductor_muscle", {"LFC_pleural_remotor_and_abductor", nullptr},
     "ThC remotion and abduction", 0, "unknown: shared equally (assumed 2)"},
}};

inline int muscle_index(const char *name) {
  for (int i = 0; i < kMuscleCount; ++i)
    if (name && std::strcmp(kMuscles[i].name, name) == 0)
      return i;
  return -1;
}

inline int dof_index(const std::string &motor) {
  for (int i = 0; i < kDofCount; ++i)
    if (motor == kDofs[i].motor)
      return i;
  return -1;
}

// Body selection: NM_FLY_BODY=legacy never selects the new body; it needs the signature
// motors; then NM_FLY_BODY=bio or the PROTO type name (either sex: DrosophilaMelanogaster or
// DrosophilaMelanogasterMale) selects it. Legacy PROTOs keep FlyEffectors.
inline bool bio_body_selected(const std::string &mode, bool signature_motors,
                              const std::string &proto_type) {
  if (mode == "legacy" || !signature_motors)
    return false;
  return mode == "bio" || proto_type == kFlyBioProtoName ||
         proto_type == std::string(kFlyBioProtoName) + "Male";
}

// The male PROTO's type name is the female's plus "Male".
inline bool fly_body_is_male(const std::string &proto_type) {
  return proto_type.size() >= 4 && proto_type.compare(proto_type.size() - 4, 4, "Male") == 0;
}
// Per-sex constants of the muscle layer (fly_body_tables.hpp, from body_spec*.json).
inline const MotorBody &motor_body(bool male) { return kMotorBodies[male ? 1 : 0]; }

// NM_FLY_AERO: "0", "off" or "false" turns the aerodynamic force off (tethered limb probes).
inline bool aero_switch_on(const std::string &value) {
  return !(value == "0" || value == "off" || value == "false");
}

// Webots joint position at the anatomical angle 0 of DOF i: the PROTO puts joint zero at
// the neutral pose because Webots joint springs pull toward position 0 (D17), so
// anatomical = position + joint_zero(i).
inline double joint_zero(int i) { return kJointZeroIsNeutral ? kDofs[i].neutral_rad : 0.0; }

// Mirror sign of a right-side DOF: the right axis is the axial-vector mirror (x, -y, z
// reflection, so a -> (-ax, ay, -az)) of the left axis times this sign. Left DOFs: +1.
inline double mirror_sign(const std::string &motor) {
  if (motor.size() < 3 || motor[0] != 'r')
    return 1.0;
  const int right = dof_index(motor);
  const int left = dof_index("l" + motor.substr(1));
  if (right < 0 || left < 0)
    return 1.0;
  const double *a = kDofs[left].axis;
  const double *b = kDofs[right].axis;
  const double d = -a[0] * b[0] + a[1] * b[1] - a[2] * b[2];
  return d >= 0.0 ? 1.0 : -1.0;
}

// ---------------------------------------------------------------------------------------
// One network output, resolved.
struct MnSpec {
  std::string label;
  std::string root_id;
  std::string cell_type;
  std::string side;
  Effector effector = Effector::none;
  // Leg MNs.
  Leg leg = Leg::count;
  std::vector<int> muscles;  // kMuscles indices
  MnKinetics kinetics = MnKinetics::intermediate;
  double force_share = 0.0;  // share of the muscle's peak force this MN's motor units give
  std::vector<double> shares;  // per entry of `muscles` (M4 networks: from the MN pool)
  // A leg muscle without a musculoskeletal unit (tarsal muscles): its DOF and direction.
  int direct_dof = -1;
  double direct_sign = 0.0;
  std::string action;
  // Wing and proboscis MNs.
  int flight_class = -1;
  int proboscis_class = -1;
  // MNs sharing this MN's muscle on its leg, or its proboscis class on its side (0: unknown).
  int pool = 0;
  // Why an MN drives nothing (empty for a resolved MN and for non-MN outputs).
  std::string inert;
  // Provenance.
  int csv_row = -1;    // mn_joint_map.csv row (M2 network)
  int table_row = -1;  // kMnOutputs row (M4 networks)
  std::string dataset;
  std::string peripheral_target;
  std::string confidence;
  std::string flags;
  // Tibia flexor MNs: their motor-unit class (FlexorClass), -1 for every other MN.
  int flexor_class = -1;
  // Middle-leg tergotrochanter MNs (the jump muscle TTM's pool on the T2 leg; fly_muscles.hpp
  // "Middle-leg trochanter depression calibrated to Zumstein 2004").
  bool tdt = false;
};

// ---------------------------------------------------------------------------------------
// M4 MN labels: MN:<type>[:<class>]:<L|R|U>:<id> (schema aarnn-fly-bio-labels-v1).
struct MnLabel {
  bool ok = false;
  std::string type;
  std::string cls;   // flight or proboscis class token, when the label carries one
  std::string side;  // left, right or unresolved
  std::string id;    // connectome id (18-digit BANC root id or short male CNS id)
};

inline MnLabel parse_mn_label(const std::string &label) {
  MnLabel out;
  if (label.rfind("MN:", 0) != 0)
    return out;
  std::vector<std::string> f;
  std::size_t start = 3;
  for (;;) {
    const std::size_t colon = label.find(':', start);
    f.push_back(label.substr(start, colon == std::string::npos ? std::string::npos
                                                                : colon - start));
    if (colon == std::string::npos)
      break;
    start = colon + 1;
  }
  if (f.size() != 3 && f.size() != 4)
    return out;
  const std::string &side = f[f.size() - 2];
  const std::string &id = f.back();
  if (f[0].empty() || (f.size() == 4 && f[1].empty()) || id.empty() ||
      !std::all_of(id.begin(), id.end(), [](char c) { return c >= '0' && c <= '9'; }))
    return out;
  if (side == "L")
    out.side = "left";
  else if (side == "R")
    out.side = "right";
  else if (side == "U")
    out.side = "unresolved";
  else
    return out;
  out.type = f[0];
  out.cls = f.size() == 4 ? f[1] : "";
  out.id = id;
  out.ok = true;
  return out;
}

// The kMnOutputs row with exactly this label, or -1.
inline int mn_output_row(const std::string &label) {
  static const std::map<std::string, int> index = [] {
    std::map<std::string, int> m;
    for (int i = 0; i < kMnOutputRows; ++i)
      m.emplace(kMnOutputs[i].label, i);
    return m;
  }();
  const auto it = index.find(label);
  return it == index.end() ? -1 : it->second;
}

inline std::vector<std::string> words(const char *text) {
  std::vector<std::string> out;
  std::string w;
  for (const char *p = text;; ++p) {
    if (*p == ' ' || *p == '\0') {
      if (!w.empty())
        out.push_back(w);
      w.clear();
      if (*p == '\0')
        break;
    } else {
      w.push_back(*p);
    }
  }
  return out;
}

// The leg of a body motor name (lf_fti -> Leg::lf), or Leg::count.
inline Leg leg_of_motor(const std::string &motor) {
  for (int l = 0; l < 6; ++l)
    if (motor.rfind(std::string(kLegPrefix[l]) + "_", 0) == 0)
      return static_cast<Leg>(l);
  return Leg::count;
}

// Leg muscles without a musculoskeletal unit (mn_outputs model_units empty): the whole
// muscle's action on its one DOF, in the left-front convention (+1/-1; 0 = not tabled, the
// MN stays inert). TiTa + is flexion (claw and tarsus down, D56).
struct LegDirectMuscle {
  const char *peripheral_target;
  double sign;
  const char *action;
  const char *source;
};

inline constexpr std::array<LegDirectMuscle, 4> kLegDirectMuscles{{
    {"long_tendon_muscle", 1.0, "TiTa flexion (claw flexion, tarsal depression)",
     "Soler et al. 2004 Development 131:6041; Azevedo et al. 2024 (ltm MNs)"},
    {"tarsus_depressor_muscle", 1.0, "TiTa flexion (tarsal depression)",
     "Soler et al. 2004; Azevedo et al. 2024"},
    {"tarsus_levator_muscle", -1.0, "TiTa extension (tarsal levation)",
     "Soler et al. 2004; Azevedo et al. 2024"},
    {"femur_reductor_muscle", 0.0, "femur reduction (CTr roll): direction not tabled",
     "Snodgrass 1935: reduction = posterior deflection of the femur; sign on this body "
     "unmeasured (D58 follow-up); Soler et al. 2004's attachments not verifiable (abstract "
     "only, 23 Dec 2026)"},
}};

// One side's full drive of a leg muscle without a musculoskeletal unit (model N m): the
// D27 rule of the proboscis, where a bilateral pair (2 x kProboscisSideDrive) holds the far
// end of the range against the joint spring; a leg muscle has no partner, so the whole
// muscle gets the pair's drive. Positive; the caller applies the direction.
inline double direct_muscle_unit(int dof, double sign, bool male) {
  if (dof < 0 || dof >= kDofCount || sign == 0.0)
    return 0.0;
  const DofSpec &d = kDofs[dof];
  const double excursion = sign > 0.0 ? d.max_rad - d.neutral_rad : d.neutral_rad - d.min_rad;
  return 2.0 * kProboscisSideDrive * motor_body(male).dofs[dof].stiffness_model *
         std::max(0.0, excursion);
}

inline std::string root_id_of(const std::string &label) {
  std::string best;
  std::string run;
  for (char ch : label + "_") {
    if (std::isdigit(static_cast<unsigned char>(ch))) {
      run.push_back(ch);
    } else {
      if (run.size() >= 15 && run.size() > best.size())
        best = run;
      run.clear();
    }
  }
  return best;
}

inline Leg leg_of(const std::string &side, const std::string &effector) {
  const bool right = side == "right";
  int position = -1;
  if (effector == "front_leg")
    position = 0;
  else if (effector == "middle_leg")
    position = 1;
  else if (effector == "hind_leg")
    position = 2;
  if (position < 0)
    return Leg::count;
  return static_cast<Leg>((right ? 3 : 0) + position);
}

inline bool contains(const std::string &text, const char *part) {
  return text.find(part) != std::string::npos;
}

// ---------------------------------------------------------------------------------------
// Tibia flexion by motor-unit class (local change, vendor/se/LOCAL_CHANGES.md "Front-leg
// tibia flexion calibrated to Azevedo 2020", and "Middle- and hind-leg tibia flexion scaled
// by femur geometry" for the other legs). Azevedo et al. 2020 (eLife
// 9:e56754, PMID 32490810, doi:10.7554/eLife.56754) recorded the front-leg tibia flexor's
// motor units as three classes: one fast MN (R81A07) on the large fibres in the middle of
// the femur, 2-5 intermediate MNs (R22A08) on the proximal fibres, and a slow MN (R35C09),
// "one of 8-9 motor neurons" on the fibres at the distal tip of the femur (muscle 41, the
// "reductor", with its own tendon). The classes here:
//   fast:          BANC tibia_flexor_Fast (the one BANC annotates as fast);
//   intermediate:  every other tibia_flexor_muscle MN (male CNS: all of them, since it has
//                  no fast annotation; their pool then carries the fast class's share too);
//   slow:          accessory_tibia_flexor_muscle MNs (distal femur). Azevedo identified
//                  one of them as slow; the others are given the class of the fibre
//                  region they share (an inference, not a recording).
// Azevedo recorded the front leg only. The middle and hind legs get the same classes by the
// same annotations (BANC annotates tibia_flexor_Fast on lm, lh and rh, and accessory tibia
// flexor MNs on every leg): an inference from shared annotation, not a recording.
enum class FlexorClass : int { fast = 0, intermediate = 1, slow = 2 };

// Each class's share of the flexor's full force: single-spike force at the tibia tip
// (Azevedo et al. 2020, Results and Fig. 4: fast ~10 uN, intermediate ~1 uN, slow
// "<0.1 uN", taken at that bound) times the class's MN count (Discussion: 1 fast, 2-5
// intermediate, 8-9 slow; midpoints 3.5 and 8.5). Derived: it assumes the same
// twitch-to-tetanus ratio in every class (no Drosophila tetanic force by class was found).
inline constexpr double kFlexorSpikeForceUN[3] = {10.0, 1.0, 0.1};
inline constexpr double kFlexorClassCount[3] = {1.0, 3.5, 8.5};

inline double flexor_class_fraction(int c) {
  double total = 0.0;
  for (int k = 0; k < 3; ++k)
    total += kFlexorSpikeForceUN[k] * kFlexorClassCount[k];
  return c >= 0 && c < 3 ? kFlexorSpikeForceUN[c] * kFlexorClassCount[c] / total : 0.0;
}

inline bool leg_is_front(Leg leg) { return leg == Leg::lf || leg == Leg::rf; }
inline bool leg_is_middle(Leg leg) { return leg == Leg::lm || leg == Leg::rm; }

// The class of a resolved leg MN on the tibia flexor unit, or -1.
inline int tibia_flexor_class(const MnSpec &s) {
  if (s.leg == Leg::count)
    return -1;
  if (s.peripheral_target == "tibia_flexor_muscle")
    return static_cast<int>(contains(s.cell_type, "Fast") || contains(s.cell_type, "fast")
                                ? FlexorClass::fast
                                : FlexorClass::intermediate);
  if (s.peripheral_target == "accessory_tibia_flexor_muscle")
    return static_cast<int>(FlexorClass::slow);
  return -1;
}

inline bool alias_match(const char *aliases, const std::string &token) {
  std::string word;
  for (const char *p = aliases;; ++p) {
    if (*p == ' ' || *p == '\0') {
      if (!word.empty() && word == token)
        return true;
      word.clear();
      if (*p == '\0')
        break;
    } else {
      word.push_back(*p);
    }
  }
  return false;
}

// Flight or proboscis class of a cell type (MN label tokens), or -1.
inline int flight_class_of(const std::string &cell_type) {
  for (std::size_t i = 0; i < kFlightMuscles.size(); ++i)
    if (alias_match(kFlightMuscles[i].aliases, cell_type))
      return static_cast<int>(i);
  return -1;
}

inline int proboscis_class_of(const std::string &cell_type) {
  for (std::size_t i = 0; i < kProboscisMuscles.size(); ++i)
    if (alias_match(kProboscisMuscles[i].aliases, cell_type))
      return static_cast<int>(i);
  return -1;
}

// A class named in mn_outputs_*.csv (its "class" column): the class name itself (MNx, DLM)
// or one of its aliases.
inline int flight_class_named(const std::string &cls) {
  for (std::size_t i = 0; i < kFlightMuscles.size(); ++i)
    if (cls == kFlightMuscles[i].name)
      return static_cast<int>(i);
  return cls.empty() ? -1 : flight_class_of(cls);
}

inline int proboscis_class_named(const std::string &cls) {
  for (std::size_t i = 0; i < kProboscisMuscles.size(); ++i)
    if (cls == kProboscisMuscles[i].name)
      return static_cast<int>(i);
  return cls.empty() ? -1 : proboscis_class_of(cls);
}

// Resolve one mn_joint_map.csv row (the table's own fields, never its output index).
inline MnSpec resolve_csv_row(int row) {
  const MnCsvRow &r = kMnCsv[row];
  MnSpec spec;
  spec.label = r.actuator;
  spec.root_id = root_id_of(r.actuator);
  spec.cell_type = r.cell_type_banc;
  spec.side = r.side;
  spec.csv_row = row;
  spec.confidence = r.mapping_confidence;
  const std::string target = r.peripheral_target;
  const std::string evidence = r.mapping_evidence;
  if (contains(evidence, "LR_TYPE_CONFLICT"))
    spec.flags += "LR_TYPE_CONFLICT;";
  if (contains(spec.confidence, "conflict"))
    spec.flags += "MANC_TYPE_CONFLICT;";
  if (std::string(r.body_part_effector) == "wing") {
    spec.effector = Effector::wing;
    std::string type = spec.cell_type;
    if (target == "pleurosternal_muscle") {
      // BANC PSn_u; MANC calls it a ps1 MN (likely the left homologue of PS1).
      type = "ps1";
      spec.flags += "PSn_u_AS_ps1;";
    } else if (target == "ps1_muscle") {
      type = "ps1";
    }
    spec.flight_class = flight_class_of(type);
    if (contains(r.command_direction, "check"))
      spec.flags += "SIGN_CHECK;";
    spec.action = spec.flight_class >= 0 ? kFlightMuscles[spec.flight_class].name : "";
    return spec;
  }
  spec.leg = leg_of(spec.side, r.body_part_effector);
  for (const auto &map : kLegMuscleMap) {
    if (target != map.peripheral_target)
      continue;
    for (const char *name : map.muscles)
      if (name && muscle_index(name) >= 0)
        spec.muscles.push_back(muscle_index(name));
    spec.action = map.action;
    const int count = map.anatomical_mn_count > 0 ? map.anatomical_mn_count : 2;
    spec.force_share = 1.0 / count;
  }
  if (contains(spec.cell_type, "SETi")) {
    // Slow and fast motor units of the same muscle: the slow unit gives a small share
    // (single-spike force <0.1 uN vs ~10 uN for fast units, Azevedo et al. 2020; tetanic
    // shares are not measured in Drosophila, so this split is an estimate).
    spec.kinetics = MnKinetics::slow;
    spec.force_share = 0.1;
  } else if (contains(spec.cell_type, "FETi")) {
    spec.kinetics = MnKinetics::fast;
    spec.force_share = 0.9;
  } else {
    spec.kinetics = MnKinetics::intermediate;
  }
  if (spec.leg != Leg::count && !spec.muscles.empty())
    spec.effector = Effector::leg_muscle;
  return spec;
}

// ---------------------------------------------------------------------------------------
// BANC label gaps (local change, LOCAL_CHANGES.md "BANC label gaps"; coordinator 24 Dec). Leg MN
// complements are bilaterally symmetric, so a class or muscle that has MNs on one side of a leg
// pair and none on the other is a label gap, not a biological absence. pool_audit.cpp (the static
// L/R audit of the interface the world builds) found three in the female's BANC v888 table, each
// of which the code turned into a per-side force difference. Each row below relabels one MN from
// homology evidence (target/flyc/scripts/banc_label_gaps.py on a verified archive copy of BANC v888:
// banc_888_meta.feather, banc_888_edgelist_simple_v3.feather; Bates et al. 2026 Nature,
// doi:10.1038/s41586-026-10735-w, CC BY 4.0). The network's label is unchanged (the brain is
// untouched); only the MN's body mapping changes. nullptr keeps the table's field.
struct LabelGapFix {
  const char *dataset;
  const char *root_id;
  const char *cell_type;
  const char *peripheral_target;
  const char *dofs;
  const char *model_units;
  const char *action;
  const char *evidence;
};

inline constexpr std::array<LabelGapFix, 28> kLabelGapFixes{{
    // 1. rm tibia flexor: BANC types one tibia_flexor_Fast in each of lf, lm, lh, rf and rh
    //    (1 Fast + 4 plain) and none in rm (5 plain). Leg MNs are recruited small to large and the
    //    fast flexor is the largest (Azevedo et al. 2020 eLife 9:e56754, doi:10.7554/eLife.56754);
    //    a leg MN's input synapse count tracks its size (r = 0.94, Lesser et al. 2024 Nature
    //    631:369, doi:10.1038/s41586-024-07600-z). In BANC the Fast-typed MN has the longest
    //    cable and the most inputs in 4 of the 5 typed legs (lf, lm, lh, rh; rf second). In rm one
    //    MN is the largest on every measure, by a wide margin: cable 5,496 um (next 4,453), inputs
    //    7,381 (next 5,094), volume 43 um3 (next 23). Connectivity (input profile by presynaptic
    //    type) does not separate fast from intermediate flexors (lm Fast vs lm plain: cosine
    //    0.79-0.96), so it is not used. Its MANC type reads "Acc. ti flexor MN" (the other rm
    //    flexors "Ti flexor MN"); its maleCNS type is "Ti flexor MN". Confidence: moderate (size
    //    rule). Either way the rm pool gets lm's composition (1 Fast + 4 plain).
    {"banc", "720575941573687049", "tibia_flexor_Fast", nullptr, nullptr, nullptr, nullptr,
     "rm fast tibia flexor by the size rule (largest cable, inputs and volume of the rm pool)"},
    // 2. Middle-leg MNml29 pair: BANC types the rm member sternal_adductor_MesoLN_dorsal_5 and its
    //    lm homolog pleural_remotor_and_abductor_MesoLN_dorsal_5 (both MANC type MNml29; input
    //    profile cosine 0.958, inputs 1,419 vs 1,556). BANC disagrees with itself, so the tie is
    //    broken by the male CNS: there MNml29 sits in the remotor/abductor pool on both middle
    //    legs, beside a separate "Sternal adductor MN" on each side, so MNml29 is not the
    //    adductor. The female homologs of the male's middle sternal adductor (maleCNS NBLAST type
    //    "Sternal adductor MN") are BANC-typed accessory_trochanter_flexor on both sides (lm
    //    720575941537008370, rm 720575941459438224) and stay so (BANC typing wins for the female).
    //    Result: neither female middle leg has a sternal adductor MN, symmetrically.
    {"banc", "720575941644474312", nullptr, "pleural_remotor_and_abductor_muscle", "rm_thc_pitch rm_thc_yaw",
     "LFC_pleural_remotor_and_abductor", "ThC remotion and abduction",
     "rm MNml29 as its lm homolog (BANC lm typing, connectivity 0.958, male CNS MNml29 pool)"},
    // 3. BANC wins over the importer's MANC bilateral consensus (26 MNs, 8 keys). The import
    //    (crates/aarnn-connectome-import/src/fly_motor.rs, MancRule::Consensus until 30 Dec 2026)
    //    sent an MN to its MANC type's target where the same (BANC target, neuromere) -> MANC
    //    target disagreement is found on both sides (MANC MN types: Cheong et al. 2026 eLife 13,
    //    doi:10.7554/eLife.96084). BANC is the female's own connectome, so its typing wins over MANC
    //    (the male VNC) for the female (coordinator 24 Dec); each MN takes its BANC target with the
    //    DOFs, unit and action of the other MNs of that target on its leg. Rows generated from
    //    nets_v13_enc/banc_tables/mn_target_conflicts.csv (rule bilateral_consensus). Among them the
    //    hind accessory_tibia_flexor_B / _C rows the consensus sent to the tibia extensor (lh 2, rh 1:
    //    the lh / rh extensor pool asymmetry pool_audit found). Counts after (L / R): middle femur
    //    reductor 6 / 6 and remotor 1 / 1 (was 4 / 2 and 3 / 4 before these rows and row 2), hind femur
    //    reductor 5 / 5 and remotor 1 / 1 (was 2 / 3 and 4 / 3), hind tibia extensor 2 / 2.
    //    Since 30 Dec 2026 the importer keeps BANC's target too (fly_motor::mark_two_sided records
    //    these as two-sided disagreements), so these rows match a new import's table and change
    //    nothing there; they still correct the kMnOutputs rows generated before. The importer test
    //    the_import_resolves_the_body_banc_wins_rows_as_the_body_does reads these rows.
    {"banc", "720575941561977088", nullptr, "tarsus_depressor_muscle",
     "lf_tita", "",
     "TiTa depression (tarsus flexion)",
     "BANC tarsus_depressor_B over MANC Acc. ti flexor MN (accessory_tibia_flexor_muscle)"},
    {"banc", "720575941496126793", nullptr, "tarsus_depressor_muscle",
     "rf_tita", "",
     "TiTa depression (tarsus flexion)",
     "BANC tarsus_depressor_B over MANC Acc. ti flexor MN (accessory_tibia_flexor_muscle)"},
    {"banc", "720575941626654410", nullptr, "tarsus_depressor_muscle",
     "rf_tita", "",
     "TiTa depression (tarsus flexion)",
     "BANC tarsus_depressor_A over MANC Acc. ti flexor MN (accessory_tibia_flexor_muscle)"},
    {"banc", "720575941720492346", nullptr, "tarsus_depressor_muscle",
     "lf_tita", "",
     "TiTa depression (tarsus flexion)",
     "BANC tarsus_depressor_B over MANC Ta levator MN (tarsus_levator_muscle)"},
    {"banc", "720575941560573608", nullptr, "tarsus_depressor_muscle",
     "rf_tita", "",
     "TiTa depression (tarsus flexion)",
     "BANC tarsus_depressor_retro_tarsus_depressor over MANC Ta levator MN (tarsus_levator_muscle)"},
    {"banc", "720575941470371851", nullptr, "femur_reductor_muscle",
     "lm_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941471300448", nullptr, "femur_reductor_muscle",
     "lm_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941478307380", nullptr, "femur_reductor_muscle",
     "rm_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941505580066", nullptr, "femur_reductor_muscle",
     "rm_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941513362252", nullptr, "femur_reductor_muscle",
     "rm_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941585484766", nullptr, "femur_reductor_muscle",
     "rm_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941595151237", nullptr, "sternotrochanter_extensor_muscle",
     "lm_ctr_pitch lm_ctr_roll", "LFF_sterno-tergo-trochanter_extensor_a LFF_sterno-tergo-trochanter_extensor_b",
     "CTr extension (femur depression)",
     "BANC sternotrochanter_extensor_MesoLN_dorsal_3 over MANC Tergotr. MN (tergotrochanter_extensor_muscle)"},
    {"banc", "720575941574008502", nullptr, "sternotrochanter_extensor_muscle",
     "rm_ctr_pitch rm_ctr_roll", "LFF_sterno-tergo-trochanter_extensor_a LFF_sterno-tergo-trochanter_extensor_b",
     "CTr extension (femur depression)",
     "BANC sternotrochanter_extensor_MesoLN_dorsal_3 over MANC Tergotr. MN (tergotrochanter_extensor_muscle)"},
    {"banc", "720575941612158026", nullptr, "accessory_tibia_flexor_muscle",
     "lh_fti", "LFTibia_flex_93434",
     "FTi flexion (accessory flexor, distal femur)",
     "BANC accessory_tibia_flexor_B over MANC ltm MN (long_tendon_muscle)"},
    {"banc", "720575941532464562", nullptr, "accessory_tibia_flexor_muscle",
     "rh_fti", "LFTibia_flex_93434",
     "FTi flexion (accessory flexor, distal femur)",
     "BANC accessory_tibia_flexor_B over MANC ltm MN (long_tendon_muscle)"},
    {"banc", "720575941572076445", nullptr, "accessory_tibia_flexor_muscle",
     "rh_fti", "LFTibia_flex_93434",
     "FTi flexion (accessory flexor, distal femur)",
     "BANC accessory_tibia_flexor_B over MANC ltm MN (long_tendon_muscle)"},
    {"banc", "720575941487732432", nullptr, "accessory_tibia_flexor_muscle",
     "lh_fti", "LFTibia_flex_93434",
     "FTi flexion (accessory flexor, distal femur)",
     "BANC accessory_tibia_flexor_B over MANC Ti extensor MN (tibia_extensor_muscle)"},
    {"banc", "720575941499865211", nullptr, "accessory_tibia_flexor_muscle",
     "lh_fti", "LFTibia_flex_93434",
     "FTi flexion (accessory flexor, distal femur)",
     "BANC accessory_tibia_flexor_C over MANC Ti extensor MN (tibia_extensor_muscle)"},
    {"banc", "720575941463793552", nullptr, "accessory_tibia_flexor_muscle",
     "rh_fti", "LFTibia_flex_93434",
     "FTi flexion (accessory flexor, distal femur)",
     "BANC accessory_tibia_flexor_C over MANC Ti extensor MN (tibia_extensor_muscle)"},
    {"banc", "720575941414478484", nullptr, "femur_reductor_muscle",
     "lh_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor_dorsomedial_ribbon over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941454495145", nullptr, "femur_reductor_muscle",
     "lh_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor_dorsomedial_ribbon over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941595299111", nullptr, "femur_reductor_muscle",
     "lh_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor_dorsomedial_ribbon over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941431976718", nullptr, "femur_reductor_muscle",
     "rh_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941524856164", nullptr, "femur_reductor_muscle",
     "rh_ctr_roll", "",
     "trochanter-femur reduction (femur rotation about its long axis)",
     "BANC femur_reductor over MANC Pleural remotor/abductor MN (pleural_remotor_and_abductor_muscle)"},
    {"banc", "720575941502849623", nullptr, "trochanter_extensor_muscle",
     "lh_ctr_pitch lh_ctr_roll", "LFF_trochanter_extensor",
     "CTr extension (femur depression)",
     "BANC trochanter_extensor_LinJ over MANC Sternotrochanter MN (sternotrochanter_extensor_muscle)"},
    {"banc", "720575941543372649", nullptr, "trochanter_extensor_muscle",
     "rh_ctr_pitch rh_ctr_roll", "LFF_trochanter_extensor",
     "CTr extension (femur depression)",
     "BANC trochanter_extensor_MetaLN over MANC Sternotrochanter MN (sternotrochanter_extensor_muscle)"},
}};

inline const LabelGapFix *label_gap_fix(const char *dataset, const std::string &root_id) {
  for (const auto &fix : kLabelGapFixes)
    if (std::strcmp(fix.dataset, dataset) == 0 && root_id == fix.root_id)
      return &fix;
  return nullptr;
}

// Resolve one kMnOutputs row (an M4 network's MN) from the table's own fields.
inline MnSpec resolve_mn_output(int row) {
  MnOutputRow r = kMnOutputs[row];
  MnSpec spec;
  spec.label = r.label;
  spec.root_id = parse_mn_label(r.label).id;
  if (const LabelGapFix *fix = label_gap_fix(r.dataset, spec.root_id)) {
    if (fix->cell_type)
      r.cell_type = fix->cell_type;
    if (fix->peripheral_target)
      r.peripheral_target = fix->peripheral_target;
    if (fix->dofs)
      r.dofs = fix->dofs;
    if (fix->model_units)
      r.model_units = fix->model_units;
    if (fix->action)
      r.action = fix->action;
    spec.flags += "LABEL_GAP_FIX;";
  }
  spec.cell_type = r.cell_type;
  spec.side = r.side;
  spec.table_row = row;
  spec.dataset = r.dataset;
  spec.peripheral_target = r.peripheral_target;
  spec.confidence = r.confidence;
  spec.action = r.action;
  const std::string effector = r.effector;
  const std::string target = r.peripheral_target;
  if (spec.side != "left" && spec.side != "right") {
    spec.inert = "unresolved_side";
    return spec;
  }
  if (effector == "leg_muscle") {
    const auto dofs = words(r.dofs);
    if (dofs.empty()) {
      spec.inert = "leg_muscle_unidentified";
      return spec;
    }
    spec.leg = leg_of_motor(dofs[0]);
    if (spec.leg == Leg::count || leg_is_right(spec.leg) != (spec.side == "right")) {
      spec.inert = "leg_side_mismatch";
      spec.leg = Leg::count;
      return spec;
    }
    for (const auto &unit : words(r.model_units)) {
      const int m = muscle_index(unit.c_str());
      if (m < 0) {
        spec.inert = "unknown_model_unit";
        spec.muscles.clear();
        return spec;
      }
      spec.muscles.push_back(m);
    }
    // FETi/SETi: the fast and slow motor units of the tibia extensor (fly_muscles.hpp)
    if (contains(spec.cell_type, "FETi"))
      spec.kinetics = MnKinetics::fast;
    else if (contains(spec.cell_type, "SETi"))
      spec.kinetics = MnKinetics::slow;
    if (!spec.muscles.empty()) {
      // tibia flexor: its class's kinetics (fly_muscles.hpp) and share (share_pools)
      spec.flexor_class = tibia_flexor_class(spec);
      // middle-leg tergotrochanter: the TTM pool (fly_muscles.hpp, Zumstein 2004)
      spec.tdt = leg_is_middle(spec.leg) && spec.peripheral_target == "tergotrochanter_extensor_muscle";
      if (spec.flexor_class >= 0) {
        static constexpr MnKinetics kinetics[3] = {MnKinetics::fast, MnKinetics::intermediate,
                                                   MnKinetics::slow};
        spec.kinetics = kinetics[spec.flexor_class];
      }
      spec.effector = Effector::leg_muscle;
      return spec;
    }
    for (const auto &d : kLegDirectMuscles) {
      if (target != d.peripheral_target)
        continue;
      const int dof = dofs.size() == 1 ? dof_index(dofs[0]) : -1;
      if (d.sign == 0.0 || dof < 0)
        break;
      spec.direct_dof = dof;
      spec.direct_sign = d.sign * mirror_sign(dofs[0]);
      spec.action = d.action;
      spec.effector = Effector::leg_muscle;
      return spec;
    }
    spec.inert = "leg_direction_untabled";
    return spec;
  }
  if (effector == "wing") {
    spec.flight_class = flight_class_named(r.cls);
    if (spec.flight_class < 0) {
      spec.inert = "wing_class_unknown";
      return spec;
    }
    spec.effector = Effector::wing;
    spec.action = kFlightMuscles[spec.flight_class].name;
    return spec;
  }
  if (effector == "proboscis") {
    spec.proboscis_class = proboscis_class_named(r.cls);
    if (spec.proboscis_class < 0) {
      spec.inert = "proboscis_class_unknown";
      return spec;
    }
    const auto &cls = kProboscisMuscles[spec.proboscis_class];
    spec.effector = Effector::proboscis;
    spec.action = cls.action;
    if (std::strncmp(cls.conflict, "CONFLICT", 8) == 0)
      spec.flags += "PROBOSCIS_SOURCE_CONFLICT;";
    // the class (the cell type) is followed when the annotated muscle names another one
    std::string m = r.cls;
    std::transform(m.begin(), m.end(), m.begin(), ::tolower);
    if (m.size() > 2 && m != "mnx" && !target.empty() &&
        target.find("_m" + m.substr(2)) == std::string::npos)
      spec.flags += "TARGET_CLASS_CONFLICT;";
    return spec;
  }
  // neck and abdomen MNs: no joint action per muscle is tabled yet
  spec.inert = effector + "_direction_untabled";
  return spec;
}

// Resolve a network output label. M4 MN labels are looked up in kMnOutputs; M2 labels are
// matched by root id against mn_joint_map.csv; labels that carry a flight or proboscis MN
// type (probes) select that class; anything else (DNs, interneurons) drives no muscle, and
// an MN label found nowhere, well-formed or not, is inert ("unmapped").
inline MnSpec resolve_label(const std::string &label) {
  const int table_row = mn_output_row(label);
  if (table_row >= 0)
    return resolve_mn_output(table_row);
  const std::string root = root_id_of(label);
  if (!root.empty())
    for (int row = 0; row < kMnCsvRows; ++row)
      if (root_id_of(kMnCsv[row].actuator) == root) {
        MnSpec spec = resolve_csv_row(row);
        spec.label = label;
        return spec;
      }
  MnSpec spec;
  spec.label = label;
  spec.root_id = root;
  // Tokens: split on ':' '/' ',' and spaces (labels of the form MN:<type>:<side>:<root>).
  std::vector<std::string> tokens;
  std::string token;
  for (char ch : label + ":") {
    if (ch == ':' || ch == '/' || ch == ',' || ch == ' ') {
      if (!token.empty())
        tokens.push_back(token);
      token.clear();
    } else {
      token.push_back(ch);
    }
  }
  for (const auto &t : tokens) {
    if (t == "L" || t == "left")
      spec.side = "left";
    else if (t == "R" || t == "right")
      spec.side = "right";
  }
  for (const auto &t : tokens) {
    const int flight = flight_class_of(t);
    if (flight >= 0 && !spec.side.empty()) {
      spec.effector = Effector::wing;
      spec.flight_class = flight;
      spec.cell_type = t;
      spec.action = kFlightMuscles[flight].name;
      return spec;
    }
    const int proboscis = proboscis_class_of(t);
    if (proboscis >= 0) {
      spec.effector = Effector::proboscis;
      spec.proboscis_class = proboscis;
      spec.cell_type = t;
      spec.action = kProboscisMuscles[proboscis].action;
      if (std::strncmp(kProboscisMuscles[proboscis].conflict, "CONFLICT", 8) == 0)
        spec.flags += "PROBOSCIS_SOURCE_CONFLICT;";
      return spec;
    }
  }
  // Any MN-prefixed label that no table resolves is inert and reported, malformed or not
  // (a malformed one, such as an extra ':' field, would otherwise drop out unlogged).
  if (parse_mn_label(label).ok || label.rfind("MN:", 0) == 0)
    spec.inert = "unmapped";
  return spec;
}

// The output channels of one network, resolved in output order.
struct FlyMotorMap {
  std::vector<MnSpec> outputs;
  std::size_t leg = 0, wing = 0, proboscis = 0, none = 0;
  // Inert MNs by reason (output indices), for one log line per reason.
  std::map<std::string, std::vector<std::size_t>> inert;

  static FlyMotorMap from_labels(const std::vector<std::string> &labels) {
    FlyMotorMap map;
    for (const auto &label : labels) {
      map.outputs.push_back(resolve_label(label));
      const MnSpec &spec = map.outputs.back();
      switch (spec.effector) {
        case Effector::leg_muscle: ++map.leg; break;
        case Effector::wing: ++map.wing; break;
        case Effector::proboscis: ++map.proboscis; break;
        case Effector::none: ++map.none; break;
      }
      if (!spec.inert.empty())
        map.inert[spec.inert].push_back(map.outputs.size() - 1);
    }
    map.share_pools();
    return map;
  }

  // Label gaps (BANC label gaps, LOCAL_CHANGES.md): every (leg pair, peripheral target, motor-unit
  // class) with resolved leg MNs on one side only, as "<pair> <target> <class>: L n / R n". Leg MN
  // complements are bilaterally symmetric, so each is a gap in the labels (or in a class derived
  // from a per-side count, such as the LTM size-rank classes), not a biological absence. Call it
  // after every class is assigned (the LTM classes: nm_fly_ltm::assign_ltm_kinetics). Empty for a
  // gap-free map. The world logs these; pool_audit fails on them.
  std::vector<std::string> side_gaps() const {
    static constexpr const char *kPair[3] = {"f", "m", "h"};
    static constexpr const char *kClass[3] = {"slow", "intermediate", "fast"};
    std::map<std::tuple<int, std::string, int>, std::array<int, 2>> n;
    for (const auto &spec : outputs) {
      if (spec.effector != Effector::leg_muscle || !spec.inert.empty() || spec.leg == Leg::count)
        continue;
      const int l = static_cast<int>(spec.leg);
      ++n[{l % 3, spec.peripheral_target, static_cast<int>(spec.kinetics)}][l < 3 ? 0 : 1];
    }
    std::vector<std::string> gaps;
    for (const auto &[key, c] : n)
      if ((c[0] == 0) != (c[1] == 0))
        gaps.push_back(std::string(kPair[std::get<0>(key)]) + " " + std::get<1>(key) + " " +
                       kClass[std::get<2>(key)] + ": L " + std::to_string(c[0]) + " / R " + std::to_string(c[1]));
    return gaps;
  }

  // Outputs whose body mapping a kLabelGapFixes row changed.
  std::size_t label_gap_fixes() const {
    std::size_t k = 0;
    for (const auto &spec : outputs)
      k += spec.flags.find("LABEL_GAP_FIX;") != std::string::npos ? 1 : 0;
    return k;
  }

 private:
  // Population code of the M4 networks (D58). Each musculoskeletal unit on each leg is one
  // muscle: its MNs share its peak force in proportion to their motor-unit weight (9 for the
  // fast FETi, 1 otherwise), so the shares of a pool sum to 1. A leg muscle without a unit
  // and a proboscis class divide their drive by the MNs of the pool. M2 rows keep their
  // tabled shares.
  void share_pools() {
    std::map<std::pair<int, int>, std::vector<std::size_t>> unit_pool;
    std::map<std::pair<int, std::string>, int> direct_pool;
    std::map<std::pair<int, bool>, int> proboscis_pool;
    for (std::size_t o = 0; o < outputs.size(); ++o) {
      MnSpec &spec = outputs[o];
      if (spec.table_row < 0) {
        spec.shares.assign(spec.muscles.size(), spec.force_share);
        continue;
      }
      if (spec.effector == Effector::leg_muscle && spec.direct_dof < 0)
        for (int m : spec.muscles)
          unit_pool[{static_cast<int>(spec.leg), m}].push_back(o);
      else if (spec.effector == Effector::leg_muscle)
        ++direct_pool[{static_cast<int>(spec.leg), spec.peripheral_target}];
      else if (spec.effector == Effector::proboscis)
        ++proboscis_pool[{spec.proboscis_class, spec.side == "right"}];
    }
    const auto weight = [](const MnSpec &s) { return s.kinetics == MnKinetics::fast ? 9.0 : 1.0; };
    // Flexor classes present per (leg, unit), to tell a label gap (a class present on the
    // contralateral leg only) from a class the dataset never annotates (absent on both legs).
    std::map<std::pair<int, int>, std::array<int, 3>> classes_on;
    for (const auto &[key, members] : unit_pool)
      for (std::size_t o : members)
        if (outputs[o].flexor_class >= 0)
          ++classes_on[key][static_cast<std::size_t>(outputs[o].flexor_class)];
    for (const auto &[key, members] : unit_pool) {
      double total = 0.0;
      for (std::size_t o : members)
        total += weight(outputs[o]);
      // A tibia flexor pool whose MNs all have a class: each class gets its share
      // of the muscle (flexor_class_fraction), split equally among that class's MNs on the
      // leg. A class with no MN on either leg of the pair (the male CNS has no fast annotation)
      // passes its share to the intermediate class, or without one to the other class present.
      // A class with MNs on the contralateral leg only is a label gap (BANC label gaps,
      // LOCAL_CHANGES.md): its share is NOT moved onto another class (that made the female's rm
      // flexor 3.8x its lm homolog at tonic drive); the leg loses that share and side_gaps()
      // reports it, so the gap is fixed in the labels (kLabelGapFixes), not hidden.
      const auto mirror = classes_on.find({static_cast<int>(mirror_leg(static_cast<Leg>(key.first))), key.second});
      bool by_class = !members.empty();
      int count[3] = {0, 0, 0};
      for (std::size_t o : members) {
        const int c = outputs[o].flexor_class;
        by_class = by_class && c >= 0;
        if (c >= 0)
          ++count[c];
      }
      double frac[3] = {0.0, 0.0, 0.0};
      if (by_class) {
        for (int c = 0; c < 3; ++c)
          frac[c] = flexor_class_fraction(c);
        for (int c = 0; c < 3; ++c) {
          if (count[c] > 0)
            continue;
          if (mirror != classes_on.end() && mirror->second[static_cast<std::size_t>(c)] > 0) {
            frac[c] = 0.0;  // label gap: the share is not moved (side_gaps() reports it)
            continue;
          }
          const int to = count[1] > 0 ? 1 : (count[0] > 0 ? 0 : 2);
          frac[to] += frac[c];
          frac[c] = 0.0;
        }
      }
      for (std::size_t o : members) {
        MnSpec &spec = outputs[o];
        spec.shares.resize(spec.muscles.size(), 0.0);
        for (std::size_t k = 0; k < spec.muscles.size(); ++k)
          if (spec.muscles[k] == key.second)
            spec.shares[k] = by_class ? frac[spec.flexor_class] / count[spec.flexor_class]
                                      : weight(spec) / total;
        spec.pool = static_cast<int>(members.size());
        spec.force_share = spec.shares.empty() ? 0.0 : spec.shares[0];
      }
    }
    for (auto &spec : outputs) {
      if (spec.table_row < 0)
        continue;
      if (spec.effector == Effector::leg_muscle && spec.direct_dof >= 0)
        spec.pool = direct_pool[{static_cast<int>(spec.leg), spec.peripheral_target}];
      else if (spec.effector == Effector::proboscis)
        spec.pool = proboscis_pool[{spec.proboscis_class, spec.side == "right"}];
    }
  }
};

// The motor name of a left-front muscle DOF on another leg (lf_fti -> rm_fti).
inline std::string leg_dof(Leg leg, const char *lf_dof) {
  return std::string(kLegPrefix[static_cast<int>(leg)]) + std::string(lf_dof).substr(2);
}

}  // namespace nm_webots::fly
