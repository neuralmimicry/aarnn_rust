// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Output labels and spike drive for the drosophila_mn_muscles_v1 contract (fly_body.hpp), and
// the sensory labels of drosophila_senses_v1 (fly_senses.hpp).
//
// The fleet binding's channel_labels file names the network's outputs in output order.
// Accepted forms: an io_alignment file (output_channels[] with channel_index and
// actuator_name or connectome_node_id), or connectome_labels.output_nodes / output_nodes
// (strings, or objects with label / name / id). Each label is resolved by its connectome
// root id (fly_body.hpp), so the order only has to match the network.
//
// The AARNN API reports output spikes, not rates. FlySpikeDrive turns them into an MN
// excitation (0..1) with a leaky trace: each spike adds one unit, the trace decays with
// trace_tau_ms and `cap` recent spikes give full excitation. This adapts the API's
// sampling (frames of tens to hundreds of ms) and is not part of the body's biology; the
// muscle's own activation dynamics (fly_muscles.hpp) then act on the excitation.
// Webots-free.

#include <algorithm>
#include <cmath>
#include <map>
#include <stdexcept>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "fly_body.hpp"

namespace nm_webots::fly {

inline std::string label_of(const nlohmann::json &node) {
  if (node.is_string())
    return node.get<std::string>();
  if (node.is_number_integer())
    return std::to_string(node.get<long long>());
  if (node.is_object())
    for (const char *key : {"actuator_name", "label", "name", "connectome_node_id", "id",
                            "root_id"})
      if (node.contains(key)) {
        const auto &v = node[key];
        if (v.is_string())
          return v.get<std::string>();
        if (v.is_number_integer())
          return std::to_string(v.get<long long>());
      }
  return {};
}

inline std::vector<std::string> parse_fly_output_labels(const nlohmann::json &doc) {
  std::vector<std::string> labels;
  if (doc.contains("output_channels") && doc["output_channels"].is_array()) {
    std::map<long long, std::string> ordered;
    long long next = 0;
    for (const auto &ch : doc["output_channels"]) {
      const long long index = ch.is_object() && ch.contains("channel_index")
                                  ? ch["channel_index"].get<long long>()
                                  : next;
      next = index + 1;
      ordered[index] = label_of(ch);
    }
    for (const auto &[index, label] : ordered)
      labels.push_back(label);
    return labels;
  }
  const nlohmann::json *nodes = nullptr;
  if (doc.contains("connectome_labels") && doc["connectome_labels"].contains("output_nodes"))
    nodes = &doc["connectome_labels"]["output_nodes"];
  else if (doc.contains("output_nodes"))
    nodes = &doc["output_nodes"];
  if (nodes && nodes->is_array())
    for (const auto &node : *nodes)
      labels.push_back(label_of(node));
  return labels;
}

// Sensory labels of the drosophila_senses_v1 contract (fly_senses.hpp), in sensory frame
// order: an io_alignment file (sensory_channels[] with channel_index and sensor_name, label
// or device_port), or connectome_labels.sensory_nodes / sensory_nodes. channel_index must
// number the channels 0..n-1, each once: a gap or a duplicate would shift every later label
// onto the wrong input, so it is rejected (std::runtime_error).
inline std::vector<std::string> parse_fly_sensory_labels(const nlohmann::json &doc) {
  std::vector<std::string> labels;
  if (doc.contains("sensory_channels") && doc["sensory_channels"].is_array()) {
    std::map<long long, std::string> ordered;
    long long next = 0;
    for (const auto &ch : doc["sensory_channels"]) {
      const long long index = ch.is_object() && ch.contains("channel_index")
                                  ? ch["channel_index"].get<long long>()
                                  : next;
      if (ordered.count(index))
        throw std::runtime_error("sensory_channels: channel_index " + std::to_string(index) +
                                 " appears twice");
      next = index + 1;
      std::string label;
      if (ch.is_object())
        for (const char *key : {"sensor_name", "label", "device_port", "name"})
          if (ch.contains(key) && ch[key].is_string()) {
            label = ch[key].get<std::string>();
            break;
          }
      ordered[index] = label.empty() ? label_of(ch) : label;
    }
    long long expect = 0;
    for (const auto &[index, label] : ordered) {
      if (index != expect)
        throw std::runtime_error("sensory_channels: channel_index " + std::to_string(expect) +
                                 " is missing (next is " + std::to_string(index) +
                                 "); the indices must run 0.." +
                                 std::to_string(ordered.size() - 1));
      labels.push_back(label);
      ++expect;
    }
    return labels;
  }
  const nlohmann::json *nodes = nullptr;
  if (doc.contains("connectome_labels") && doc["connectome_labels"].contains("sensory_nodes"))
    nodes = &doc["connectome_labels"]["sensory_nodes"];
  else if (doc.contains("sensory_nodes"))
    nodes = &doc["sensory_nodes"];
  if (nodes && nodes->is_array())
    for (const auto &node : *nodes)
      labels.push_back(label_of(node));
  return labels;
}

struct FlySpikeDriveConfig {
  double trace_tau_ms = 600.0;
  double cap = 3.0;
};

class FlySpikeDrive {
 public:
  explicit FlySpikeDrive(std::size_t outputs = 0, FlySpikeDriveConfig config = {})
      : config_(config), value_(outputs, 0.0), stamp_(outputs, 0.0) {}

  void resize(std::size_t outputs) {
    value_.assign(outputs, 0.0);
    stamp_.assign(outputs, 0.0);
  }

  void spike(std::size_t output, double now_ms) {
    if (output >= value_.size())
      return;
    value_[output] = std::min(config_.cap, trace(output, now_ms) + 1.0);
    stamp_[output] = now_ms;
  }

  double trace(std::size_t output, double now_ms) const {
    if (output >= value_.size() || value_[output] <= 0.0)
      return 0.0;
    const double elapsed = std::max(0.0, now_ms - stamp_[output]);
    return value_[output] * std::exp(-elapsed / std::max(1.0, config_.trace_tau_ms));
  }

  void excitation(double now_ms, std::vector<double> &out) const {
    out.resize(value_.size());
    for (std::size_t i = 0; i < value_.size(); ++i)
      out[i] = std::clamp(trace(i, now_ms) / std::max(1e-9, config_.cap), 0.0, 1.0);
  }

  void clear() {
    std::fill(value_.begin(), value_.end(), 0.0);
    std::fill(stamp_.begin(), stamp_.end(), 0.0);
  }

 private:
  FlySpikeDriveConfig config_;
  std::vector<double> value_;
  std::vector<double> stamp_;
};

}  // namespace nm_webots::fly
