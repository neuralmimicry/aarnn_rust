// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Motor-unit classes of the long tendon muscle (the claw flexor) on each leg: "derived:
// size-principle rank (Lesser 2024) with tibia-flexor kinetics (Azevedo 2020); no LTM twitch
// data".
//
// Each leg's LTM has several MNs (8 in the front leg: Azevedo et al. 2024 Nature 631:360,
// PMID 38926570, doi:10.1038/s41586-024-07389-x, Fig. 4d), and no paper gives their twitch
// kinetics. A leg MN's input synapse count tracks its surface area (r = 0.94) and each leg
// muscle is innervated by MNs of different sizes (Lesser et al. 2024 Nature 631:369, PMID
// 38926579, doi:10.1038/s41586-024-07600-z), and leg MNs are recruited small (slow, weak)
// first to large (fast, strong) last (the size principle; tibia flexor: Azevedo et al. 2020
// eLife 9:e56754, PMID 32490810, doi:10.7554/eLife.56754). So each leg's LTM MNs are ranked
// by their input synapses (fly_ltm_units_table.hpp, from the imported connectomes) and split
// in the tibia flexor's proportions: of its ~15 MNs, 8-9 slow-like, 2-5 intermediate-like and
// one fast (anatomical estimates Azevedo et al. 2020 cites, Baek and Mann 2009 and Brierley
// et al. 2012), midpoints 8.5 : 3.5 : 1, apportioned per leg by largest remainder (so a pool
// of 6 or 7 has no fast unit, unless the contralateral leg's pool has one: class_counts_paired).
// The smallest take the slow kinetics, the middle intermediate, the largest fast
// (fly_muscles.hpp: intermediate and fast share one time course, half-maximal force 8.5 ms after
// a spike for both in Azevedo et al. 2020; the slow constants are from
// Azevedo et al. 2020 and, for the tetanus, the locust SETi of Harischandra et al. 2019).
// Force shares stay equal (1 / pool) per MN: the classes' forces per spike (Azevedo et al.
// 2020: slow < 0.1 uN, intermediate ~1, fast ~10 uN) are not applied to the LTM here.
// An MN missing from the table keeps the default (intermediate).

#include <algorithm>
#include <array>
#include <cmath>
#include <string>
#include <unordered_map>
#include <vector>

#include "fly_body.hpp"
#include "fly_ltm_units_table.hpp"

namespace nm_fly_ltm {

using nm_webots::fly::Effector;
using nm_webots::fly::FlyMotorMap;
using nm_webots::fly::MnKinetics;

// slow : intermediate : fast, midpoints of the tibia flexor pool's 8-9 : 2-5 : 1 of ~15 MNs (Azevedo et al.
// 2020, eLife 9:e56754, PMID 32490810, doi:10.7554/eLife.56754, citing Baek and Mann 2009 and
// Brierley et al. 2012)
inline constexpr std::array<double, 3> kClassShares = {8.5, 3.5, 1.0};

// Class counts for a pool of n: largest remainder on kClassShares (ties to the slower class).
inline std::array<int, 3> class_counts(int n) {
  const double total = kClassShares[0] + kClassShares[1] + kClassShares[2];
  std::array<int, 3> c{};
  std::array<double, 3> rest{};
  int used = 0;
  for (int k = 0; k < 3; ++k) {
    const double q = n * kClassShares[static_cast<std::size_t>(k)] / total;
    c[static_cast<std::size_t>(k)] = static_cast<int>(std::floor(q));
    rest[static_cast<std::size_t>(k)] = q - std::floor(q);
    used += c[static_cast<std::size_t>(k)];
  }
  while (used < n) {
    std::size_t best = 0;
    for (std::size_t k = 1; k < 3; ++k)
      if (rest[k] > rest[best])
        best = k;
    ++c[best];
    rest[best] = -1.0;
    ++used;
  }
  return c;
}

struct LtmClasses {
  std::array<std::array<int, 3>, 6> per_leg{};  // slow, intermediate, fast
  int unranked = 0;                             // LTM MNs with no synapse count
};

// A leg's class counts with the label-gap rule (BANC label gaps, vendor/se/LOCAL_CHANGES.md;
// coordinator 24 Dec): leg MN complements are bilaterally symmetric, so a class the contralateral
// leg's pool has and this leg's pool lacks (a size-rank artefact of a per-side count, e.g. 8 LTM MNs
// on one side and 7 on the other: a pool of 7 gets no fast unit) takes the contralateral leg's count
// of that class, from this leg's slowest classes first. The same rule as the MN pools'.
inline std::array<int, 3> class_counts_paired(int n, int n_contralateral) {
  std::array<int, 3> c = class_counts(n);
  const std::array<int, 3> other = class_counts(n_contralateral);
  for (int k = 2; k >= 1; --k) {  // fast, then intermediate
    const auto kk = static_cast<std::size_t>(k);
    if (c[kk] > 0 || other[kk] == 0)
      continue;
    int need = other[kk];
    for (std::size_t from = 0; from < kk && need > 0; ++from) {  // slow first
      const int keep = other[from] > 0 ? 1 : 0;  // never empty a class the other side has
      const int take = std::min(need, c[from] - keep);
      if (take <= 0)
        continue;
      c[from] -= take;
      c[kk] += take;
      need -= take;
    }
  }
  return c;
}

// Assigns the LTM MNs of `map` their class kinetics (before FlyLegMuscles::configure).
inline LtmClasses assign_ltm_kinetics(FlyMotorMap &map) {
  std::unordered_map<std::string, int> synapses;
  for (const auto &r : kLtmSynapses)
    synapses[r.label] = r.input_synapses;
  LtmClasses out;
  std::array<std::vector<std::pair<int, std::size_t>>, 6> pools;  // per leg: (input synapses, output)
  for (int leg = 0; leg < 6; ++leg) {
    auto &pool = pools[static_cast<std::size_t>(leg)];
    for (std::size_t o = 0; o < map.outputs.size(); ++o) {
      auto &spec = map.outputs[o];
      if (spec.effector != Effector::leg_muscle || spec.peripheral_target != "long_tendon_muscle" ||
          static_cast<int>(spec.leg) != leg)
        continue;
      const auto it = synapses.find(spec.label);
      if (it == synapses.end() || it->second < 0) {
        ++out.unranked;
        continue;
      }
      pool.push_back({it->second, o});
    }
    std::sort(pool.begin(), pool.end(), [&](const auto &a, const auto &b) {
      return a.first != b.first ? a.first < b.first : map.outputs[a.second].label < map.outputs[b.second].label;
    });
  }
  for (int leg = 0; leg < 6; ++leg) {
    const auto &pool = pools[static_cast<std::size_t>(leg)];
    const int mirror = leg < 3 ? leg + 3 : leg - 3;
    const auto counts = class_counts_paired(static_cast<int>(pool.size()),
                                            static_cast<int>(pools[static_cast<std::size_t>(mirror)].size()));
    out.per_leg[static_cast<std::size_t>(leg)] = counts;
    for (std::size_t i = 0; i < pool.size(); ++i) {
      const int rank = static_cast<int>(i);
      MnKinetics k = MnKinetics::fast;
      if (rank < counts[0])
        k = MnKinetics::slow;
      else if (rank < counts[0] + counts[1])
        k = MnKinetics::intermediate;
      map.outputs[pool[i].second].kinetics = k;
    }
  }
  return out;
}

}  // namespace nm_fly_ltm
