// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
#pragma once

// Sense organs of the DrosophilaMelanogaster body (ExecPlan milestone M3): the
// drosophila_senses_v1 contract. Webots-free; fly_senses_io.hpp gathers the physical state.
//
// Every sensory channel is one afferent class of fly_data/sensory_channels.csv, named
// dros_s_<organ>_<site>_<class>[_<tuning>][_<k>] and bound to its BANC v888 sensory class
// (fly_sense_tables.hpp; the CSV in aarnn_rust is authoritative). The network's own sensory
// label list sets the channel order; a label this body has no organ for stays silent and is
// reported.
//
// Each channel models the afferent, not a signal processor:
//   physical stimulus (joint angle, joint moment, contact, chemistry, light, ...)
//     -> receptor response (tonic set point, phasic velocity, Hill dose-response with
//        adaptation, Weber-adapting photoreceptor), as the CSV's response column says
//     -> firing rate (Hz, real fly time)
//     -> a spike train: by default a deterministic phase accumulator (phase seeded by the
//        label); with set_afferent_trains(AfferentTrains::renewal) (a local change,
//        LOCAL_CHANGES.md) each afferent's own renewal train: a Poisson process with a dead
//        time (kAfferentDeadTimeMs, ESTIMATED), seeded per afferent.
// The AARNN API takes one value per channel per frame and spikes the input when the value is
// >= input_spike_threshold (0.5), so take() returns 1 for every channel that fired since the
// previous take and 0 otherwise: at most one spike per channel per frame, however many the
// afferent fired. Range-fractionated members (_0, _1, ...; 0 = lowest threshold) carry
// magnitude, as the receptor populations do.
//
// One afferent per input: a network imported with afferent_inputs (aarnn-connectome-import
// [io]) has one sensory node per afferent, labelled <channel>@<cell id>. Those labels share
// their channel's transduction (the first of them leads, the others follow its rate) and each
// gets its own independent train, so the afferents of a channel no longer fire in lockstep.
// Rate functions are identical across a channel's afferents: per-afferent threshold or gain
// heterogeneity is not modelled (no distribution found to draw it from).
//
// Photoreceptors are the exception when set_photoreceptor_io(PhotoreceptorIo::graded) is
// chosen (a local change, LOCAL_CHANGES.md): R1-R8 do not spike, so each photoreceptor
// channel runs a graded phototransduction model (GradedPhotoreceptor) and take() returns its
// depolarisation as a level 0..255 instead of a spike bit.
//
// Frames and determinism: update() runs every basic step on simulated time, so spike counts
// are a function of the simulation alone. Where take() is called sets the frame: the senses
// probe takes a frame every 32 ms of simulated time, so its frames, like its counts, repeat
// exactly from run to run. The fleet controller (nm_api_robot_controller) submits a frame
// whenever its steady_clock inference_interval_ms has passed, so there a frame spans a
// varying amount of simulated time (with the real-time factor) and the frame contents are not
// reproducible run to run, although the spike trains behind them are.
//
// Time: the body is Froude-scaled (S = 8): model time = real time x sqrt(S). Rates, time
// constants and velocity thresholds below are real-fly values; FlySenseInput carries real
// units (fly_senses_io.hpp converts), except joint moments, which are compared with the
// joint's own torque scale.
//
// No controller behaviour lives here: nothing reads a channel to act, and needs are not
// wired to approach (they are learned).

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <map>
#include <string>
#include <unordered_map>
#include <vector>

#include "fly_body.hpp"
#include "fly_sense_tables.hpp"

namespace nm_webots::fly {

inline constexpr const char *kFlySenseContract = "drosophila_senses_v1";

// ---------------------------------------------------------------------------------------
// Surface chemistry. A Solid (or Robot) whose description holds
//   nm_substances: <name>=<value> ...
// carries that chemistry to whatever touches it; "nm_odours: <name>=<value> ..." makes it an
// odour source (value = concentration at 1 mm real from the source, as a dilution or, for
// co2, % above ambient). Units: mol/L for solutes; water = 1 for an aqueous surface; the
// cuticular hydrocarbons chc_* in units of one fly's own cuticle.
enum Substance : int {
  kSucrose,
  kGlucose,
  kFructose,
  kTrehalose,
  kMaltose,
  kNaCl,
  kKCl,
  kCaffeine,
  kDenatonium,
  kQuinine,
  kBerberine,
  kLobeline,
  kStrychnine,
  kCoumarin,
  kWater,
  kHexanoicAcid,
  kCo2Aqueous,
  kAminoAcids,
  kCopper,
  kZinc,
  kChc7T,
  kChc711HD,
  kSubstanceCount
};
inline constexpr std::array<const char *, kSubstanceCount> kSubstanceNames{
    {"sucrose", "glucose", "fructose", "trehalose", "maltose", "nacl", "kcl", "caffeine",
     "denatonium", "quinine", "berberine", "lobeline", "strychnine", "coumarin", "water",
     "hexanoic_acid", "co2_aq", "amino_acids", "copper", "zinc", "chc_7t", "chc_711hd"}};

enum Odour : int {
  kEthylAcetate,
  kDiacetyl,
  kMethylAcetate,
  kPropylAcetate,
  kCo2Gas,
  // 11-cis-vaccenyl acetate, the male pheromone (Or67d at1, Or65a at4; Kurtovic et al. 2007
  // Nature 446:542; Ejima et al. 2007 Curr Biol 17:599): on the male's cuticle and
  // anogenital region, absent from virgin females
  kCva,
  kOdourCount
};
inline constexpr std::array<const char *, kOdourCount> kOdourNames{
    {"ethyl_acetate", "diacetyl", "methyl_acetate", "propyl_acetate", "co2", "cva"}};

struct SubstanceTable {
  std::array<double, kSubstanceCount> c{};
  bool any = false;
};
struct OdourTable {
  std::array<double, kOdourCount> c{};
  bool any = false;
};

inline std::string lower_ascii(std::string text) {
  for (char &c : text)
    if (c >= 'A' && c <= 'Z')
      c = static_cast<char>(c - 'A' + 'a');
  return text;
}
inline bool tag_space(char c) {
  return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\f' || c == '\v' || c == ',';
}

// Parses one "<tag>: a=1 b=2" section of a description (sections separated by ';'). Tag and
// names are case-insensitive; entries are separated by whitespace or commas, and spaces may
// surround '=' ("sucrose = 0.1"). Entries that do not parse (no value, a negative or
// non-numeric value) go to `rejected` when it is given.
inline std::map<std::string, double> parse_tagged(const std::string &description,
                                                  const std::string &tag,
                                                  std::vector<std::string> *rejected = nullptr) {
  std::map<std::string, double> out;
  const std::string text = lower_ascii(description);
  std::size_t at = text.find(lower_ascii(tag) + ":");
  if (at == std::string::npos)
    return out;
  at += tag.size() + 1;
  const std::size_t end = std::min(text.find(';', at), text.size());
  // join "name = value" into "name=value"
  std::string body;
  for (std::size_t i = at; i < end; ++i) {
    if (tag_space(text[i])) {
      std::size_t j = i;
      while (j < end && tag_space(text[j]))
        ++j;
      const bool before_eq = j < end && text[j] == '=';
      const bool after_eq = !body.empty() && body.back() == '=';
      if (!before_eq && !after_eq)
        body.push_back(' ');
      i = j - 1;
      continue;
    }
    body.push_back(text[i]);
  }
  std::size_t i = 0;
  while (i < body.size()) {
    while (i < body.size() && body[i] == ' ')
      ++i;
    std::size_t j = i;
    while (j < body.size() && body[j] != ' ')
      ++j;
    if (j > i) {
      const std::string item = body.substr(i, j - i);
      const std::size_t eq = item.find('=');
      bool ok = false;
      if (eq != std::string::npos && eq > 0 && eq + 1 < item.size()) {
        char *stop = nullptr;
        const double v = std::strtod(item.c_str() + eq + 1, &stop);
        if (stop && *stop == '\0' && std::isfinite(v) && v >= 0.0) {
          out[item.substr(0, eq)] = v;
          ok = true;
        }
      }
      if (!ok && rejected)
        rejected->push_back(item);
    }
    i = j;
  }
  return out;
}

// Substance and odour tables of a description. Names the table does not know, and entries
// that do not parse, go to `unknown` (the caller reports them once per surface).
inline SubstanceTable parse_substances(const std::string &description,
                                       std::vector<std::string> *unknown = nullptr) {
  SubstanceTable t;
  for (const auto &[name, v] : parse_tagged(description, "nm_substances", unknown)) {
    bool known = false;
    for (int s = 0; s < kSubstanceCount; ++s)
      if (name == kSubstanceNames[static_cast<std::size_t>(s)]) {
        t.c[static_cast<std::size_t>(s)] = v;
        t.any = true;
        known = true;
      }
    if (!known && unknown)
      unknown->push_back(name);
  }
  return t;
}

inline OdourTable parse_odours(const std::string &description,
                               std::vector<std::string> *unknown = nullptr) {
  OdourTable t;
  for (const auto &[name, v] : parse_tagged(description, "nm_odours", unknown)) {
    bool known = false;
    for (int s = 0; s < kOdourCount; ++s)
      if (name == kOdourNames[static_cast<std::size_t>(s)]) {
        t.c[static_cast<std::size_t>(s)] = v;
        t.any = true;
        known = true;
      }
    if (!known && unknown)
      unknown->push_back(name);
  }
  return t;
}

// ---------------------------------------------------------------------------------------
// Label table: kSenseGroups expanded ({a..b} -> one label per integer).
inline std::vector<std::string> expand_pattern(const std::string &pattern) {
  const std::size_t open = pattern.find('{');
  if (open == std::string::npos)
    return {pattern};
  const std::size_t dots = pattern.find("..", open);
  const std::size_t close = pattern.find('}', open);
  if (dots == std::string::npos || close == std::string::npos || dots > close)
    return {pattern};
  const std::string a = pattern.substr(open + 1, dots - open - 1);
  const std::string b = pattern.substr(dots + 2, close - dots - 2);
  const int lo = std::atoi(a.c_str()), hi = std::atoi(b.c_str());
  std::vector<std::string> out;
  for (int v = lo; v <= hi; ++v) {
    std::string num = std::to_string(v);
    while (num.size() < a.size())
      num.insert(num.begin(), '0');
    for (auto &tail : expand_pattern(pattern.substr(close + 1)))
      out.push_back(pattern.substr(0, open) + num + tail);
  }
  return out;
}

struct SenseLabel {
  int group = -1;  // kSenseGroups index
  int k = 0;       // member index within the group (range fractionation, ommatidium)
  int n = 1;       // members in the group
};

inline const std::unordered_map<std::string, SenseLabel> &sense_label_index() {
  static const std::unordered_map<std::string, SenseLabel> index = [] {
    std::unordered_map<std::string, SenseLabel> m;
    for (int g = 0; g < kSenseGroupCount; ++g) {
      const auto labels = expand_pattern(kSenseGroups[g].label_pattern);
      for (std::size_t k = 0; k < labels.size(); ++k)
        m[labels[k]] = {g, static_cast<int>(k), static_cast<int>(labels.size())};
    }
    return m;
  }();
  return index;
}

// Every label of the table in table order (both sexes).
inline std::vector<std::string> all_sense_labels(bool male) {
  std::vector<std::string> out;
  for (int g = 0; g < kSenseGroupCount; ++g) {
    if (!male && std::string(kSenseGroups[g].sex) == "male")
      continue;
    for (auto &l : expand_pattern(kSenseGroups[g].label_pattern))
      out.push_back(l);
  }
  return out;
}

// ---------------------------------------------------------------------------------------
// The physical state the organs transduce, gathered each basic step (real fly units unless
// stated). Leg order lf lm lh rf rm rh (Leg); side 0 = left, 1 = right.
enum LegSegment : int { kCoxa, kFemur, kTibia, kTarsus1, kTarsusDistal, kLegSegments };

// Carriers of near-field sound per arista (FlySenseInput::sound_mm_s).
inline constexpr int kSoundCarriers = 2;

struct FlySenseInput {
  double dt_model_ms = 8.0;
  // joints, kDofs order: anatomical angle (rad), velocity (real rad/s), muscle torque (model)
  const double *q = nullptr;
  const double *qdot = nullptr;
  const double *torque = nullptr;
  // passive tarsal joints: deflection from neutral (rad) and its velocity (real rad/s)
  std::array<double, 6> tata{};
  std::array<double, 6> tata_dot{};
  // contact: per leg segment; head capsule and compound eye per side; proboscis
  std::array<std::array<bool, kLegSegments>, 6> leg_contact{};
  std::array<std::array<const SubstanceTable *, 2>, 6> leg_substance{};  // ta1, ta2-5
  std::array<bool, 2> head_contact{};
  std::array<bool, 2> eye_contact{};
  bool haustellum_contact = false;
  std::array<bool, 2> lobe_contact{};
  std::array<const SubstanceTable *, 2> lobe_substance{};
  std::array<bool, 2> thorax_contact{};
  std::array<bool, 2> abdomen_contact{};
  bool terminalia_contact = false;
  double pump = 0.0;  // cibarial pump MN activation (MN11/MN12), 0..1
  // body motion
  std::array<double, 3> omega_body{};   // thorax angular velocity, body frame, real rad/s
  std::array<double, 3> gravity_head{0.0, 0.0, -1.0};  // unit gravity in the head frame
  std::array<double, 3> air_head{};     // air velocity relative to the head, head frame, m/s
  // flight motor
  bool beating = false;
  double wing_power = 0.0;      // 0..1
  double wingbeat_hz = 218.0;   // real
  std::array<double, 2> wing_load_bw{};  // aerodynamic force per wing / body weight
  std::array<double, 2> wing_amplitude{};  // stroke amplitude / hover amplitude
  // chemistry at the antennae and maxillary palps; relative humidity at the antennae
  std::array<OdourTable, 2> antenna_odour{};
  std::array<OdourTable, 2> palp_odour{};
  std::array<double, 2> humidity{0.5, 0.5};
  // near-field sound at each arista from another animal's beating wings, per carrier
  // (kSoundCarriers: a wingbeat's fundamental and its second harmonic): particle-velocity
  // amplitude along that antenna's push direction (real mm/s) and frequency (real Hz);
  // 0 = silence. The own wingbeat stays in beating/wing_power (jo_rate).
  std::array<std::array<double, kSoundCarriers>, 2> sound_mm_s{};
  std::array<std::array<double, kSoundCarriers>, 2> sound_hz{};
  // compound eyes: linear RGB (0..1) per ommatidium (3 x that eye's ommatidium count, the
  // compiled kOmmatidiumCount unless set_eye_ommatidia gave a lattice), new frame flag
  std::array<const float *, 2> eye_rgb{};
  bool eye_frame = false;
};

// ---------------------------------------------------------------------------------------
// Receptor helpers.
inline double sigmoid(double x) { return 1.0 / (1.0 + std::exp(-x)); }
inline double hill(double x, double n = 1.0) {
  if (!(x > 0.0))
    return 0.0;
  const double p = std::pow(x, n);
  return p / (1.0 + p);
}
// Recruitment above a threshold: 0 at rest, 0.5 at the threshold, saturating (steepness n).
inline double above(double x, double threshold, double n = 3.0) {
  return hill(std::max(0.0, x) / std::max(1e-12, threshold), n);
}
// First-order relaxation of `state` toward `target` over dt with time constant tau.
inline double relax(double state, double target, double dt_s, double tau_s) {
  return target + (state - target) * std::exp(-dt_s / std::max(1e-6, tau_s));
}
inline constexpr double kSensePi = 3.14159265358979323846;
inline constexpr double kDegToRad = kSensePi / 180.0;

// ---------------------------------------------------------------------------------------
// Graded photoreceptors (LOCAL_CHANGES.md). R1-R8 are non-spiking: light sets a graded
// membrane potential, and the terminal releases histamine tonically in proportion. The
// model, in real fly time on its own 0.25 ms clock:
//   photon absorption: with noise on, each step absorbs a Poisson number of photons at
//     kPrPhotonsPerS x luminance (luminance 1.0 = the brightest background of Juusola &
//     Hardie 2001, doi 10.1085/jgp.117.1.3: ~3e6 photons/s, of which the cell detects about
//     a tenth; its information saturates at ~3e5 absorbed photons/s), so dim light is
//     discrete quantum events and bright light is smooth (shot noise only: the bumps' own
//     amplitude and latency variance is not modelled, so this is the noise floor);
//   Weber-like gain control: the adapting background A follows the absorbed intensity
//     (tau 0.3 s) and divides it, z = I / A^0.85 (a partial Weber law);
//   phototransduction delay and band-pass: a pure dead-time d, then a 5-stage first-order
//     cascade (Fuortes & Hodgkin 1964, doi 10.1113/jphysiol.1964.sp007415) whose peak time
//     is the measured impulse-response time to peak t_p. For R1-6 both adapt with the
//     background (Juusola & Hardie 2001): t_p 40 ms at the dimmest background (BG-4) to
//     20 ms at the brightest (BG0), dead-time ~25 ms to ~10 ms, interpolated in log
//     intensity; the bright-adapted 3-dB cut-off comes out at their ~25 Hz;
//   saturation: y = z' / (1 + z') of the filtered signal z', so the adapted plateau rises
//     from ~20 mV (BG-2) to ~30 mV (BG0) above rest, within the 25-40 mV measured bright;
//   membrane potential V = -65 mV + 60 mV x y (dark rest -60 to -75 mV, saturating
//     responses >= 60 mV; Juusola & Hardie 2001).
// R7/R8: no direct Drosophila measurement of their kinetics was found. R7/R8 input adds
// slow, low-frequency signal to the motion pathway and its loss makes R1-6 and LMC
// responses briefer (Wardill et al. 2012, doi 10.1126/science.1215317), so their t_p and
// dead-time are ASSUMED 1.5x those of R1-6 (kPrInnerSlow; PROVISIONAL). Their smaller
// rhabdomeres would also absorb fewer photons; that is not modelled either.
// Absolute light level: the renderer's linear luminance 1.0 stands for BG0 (the arena is
// lit as daylight; PROVISIONAL, kPrLogBright / kPrPhotonsPerS); below BG-2 the plateau
// (12 mV at BG-4) is higher than the few mV measured, as the partial Weber law flattens
// there (a known error). The histamine sign inversion onto the LMCs is the network's
// (photoreceptor synapses are histaminergic and inhibitory, a histamine-gated chloride
// channel; Hardie 1989, doi 10.1038/339704a0).
inline constexpr double kPrStepS = 0.25e-3;   // model clock (real s)
inline constexpr int kPrStages = 5;           // cascade order
inline constexpr int kPrRing = 168;           // dead-time line: 1.5 x 25 ms / 0.25 ms + margin
inline constexpr double kPrTpDimMs = 40.0, kPrTpBrightMs = 20.0;
inline constexpr double kPrDeadDimMs = 25.0, kPrDeadBrightMs = 10.0;
inline constexpr double kPrLogDim = -4.0, kPrLogBright = 0.0;  // BG-4, BG0 (log10 luminance)
inline constexpr double kPrInnerSlow = 1.5;   // R7/R8 vs R1-6 kinetics: PROVISIONAL
inline constexpr double kPrAdaptTauS = 0.3;
inline constexpr double kPrWeberExp = 0.85;
inline constexpr double kPrPhotonsPerS = 3e5;  // absorbed photons/s at luminance 1.0 (BG0)
inline constexpr double kPrVDarkMv = -65.0, kPrVSpanMv = 60.0;

// Deterministic photon counts (splitmix64 + exact Poisson below a mean of 30, normal above).
struct PhotonNoise {
  std::uint64_t state = 0x9e3779b97f4a7c15ull;
  double uniform() {
    std::uint64_t z = (state += 0x9e3779b97f4a7c15ull);
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ull;
    z = (z ^ (z >> 27)) * 0x94d049bb133111ebull;
    z ^= z >> 31;
    return (static_cast<double>(z >> 11) + 0.5) * (1.0 / 9007199254740992.0);
  }
  double normal() {
    const double u1 = uniform(), u2 = uniform();
    return std::sqrt(-2.0 * std::log(u1)) * std::cos(6.283185307179586 * u2);
  }
  double poisson(double mean) {
    if (mean <= 0.0)
      return 0.0;
    if (mean >= 30.0)
      return std::max(0.0, mean + std::sqrt(mean) * normal());
    const double l = std::exp(-mean);
    double p = uniform();
    int n = 0;
    while (p > l) {
      ++n;
      p *= uniform();
    }
    return n;
  }
};

struct GradedPhotoreceptor {
  std::array<float, kPrRing> ring{};
  int head = 0;
  std::array<double, kPrStages> g{};
  double a = 0.0;  // adapting background (luminance units)
  double y = 0.0;  // normalised depolarisation, 0 = dark rest, 1 = +60 mV
  double slow = 1.0;

  static double sigma(double a) { return std::pow(std::max(1e-4, a), kPrWeberExp); }
  // Background position between BG-4 (0) and BG0 (1).
  static double light_level(double a) {
    const double l = std::log10(std::max(1e-6, a));
    return std::clamp((l - kPrLogDim) / (kPrLogBright - kPrLogDim), 0.0, 1.0);
  }
  double time_to_peak_ms() const {
    const double x = light_level(a);
    return slow * (kPrTpDimMs + (kPrTpBrightMs - kPrTpDimMs) * x);
  }
  double dead_time_ms() const {
    const double x = light_level(a);
    return slow * (kPrDeadDimMs + (kPrDeadBrightMs - kPrDeadDimMs) * x);
  }
  // Steady state under luminance i (the adapted plateau).
  void prime(double i) {
    a = i;
    const double z = i / sigma(a);
    ring.fill(static_cast<float>(z));
    g.fill(z);
    y = z / (1.0 + z);
  }
  // One kPrStepS step under luminance i; with `noise`, the absorbed photons are counted.
  void step(double i, PhotonNoise *noise) {
    if (noise) {
      const double n = kPrPhotonsPerS * kPrStepS;
      i = noise->poisson(std::max(0.0, i) * n) / n;
    }
    a = relax(a, i, kPrStepS, kPrAdaptTauS);
    ring[static_cast<std::size_t>(head)] = static_cast<float>(i / sigma(a));
    const double d = dead_time_ms() * 1e-3 / kPrStepS;  // steps back
    const int d0 = std::min(kPrRing - 2, static_cast<int>(d));
    const double fr = std::min(1.0, d - d0);
    auto at = [&](int back) {
      return static_cast<double>(ring[static_cast<std::size_t>((head - back + kPrRing) % kPrRing)]);
    };
    const double z = at(d0) * (1.0 - fr) + at(d0 + 1) * fr;
    head = (head + 1) % kPrRing;
    const double tau_ms = std::max(0.2, (time_to_peak_ms() - dead_time_ms()) / (kPrStages - 1));
    const double k = 1.0 - std::exp(-kPrStepS * 1e3 / tau_ms);
    double in = z;
    for (double &s : g) {
      s += k * (in - s);
      in = s;
    }
    const double zf = std::max(0.0, g[kPrStages - 1]);
    y = zf / (1.0 + zf);
  }
  double membrane_mv() const { return kPrVDarkMv + kPrVSpanMv * y; }
};

// How photoreceptor channels reach the network: `spike` is the original Weber-adapting
// rate encoder (a phase-accumulator spike train, as every other afferent); `graded`
// carries each photoreceptor's graded depolarisation (GradedPhotoreceptor) as a level.
enum class PhotoreceptorIo { spike, graded };

// How a spiking channel turns its rate into spikes (a local change, LOCAL_CHANGES.md):
//   phase    a deterministic phase accumulator per channel, its phase seeded by the label
//            (the original encoder);
//   renewal  an independent renewal process per channel: Poisson at the channel's
//            instantaneous rate outside an absolute dead time after each spike, its random
//            stream seeded by the label. With one label per afferent (`<channel>@<cell id>`,
//            the importer's io.afferent_inputs) every afferent of a population fires on its
//            own timing, as the sensilla of a population do, instead of all of them taking
//            the channel's single train. Outside the dead time tau the hazard is
//            r / (1 - r tau), so the mean rate stays r (a dead-time renewal process fires at
//            h / (1 + h tau)); r is capped at 0.9 / tau.
enum class AfferentTrains { phase, renewal };
// Absolute dead time of the renewal trains, real fly ms. ESTIMATED [E]: no insect
// mechanoreceptor afferent refractory period was found on PubMed. It must exceed the
// network frame (2 model ms = 0.71 real ms, one spike per input per frame) and stay below
// the shortest interval of the fastest encoder here (420 Hz, 2.4 ms); 1 ms is in that range.
// The 2 ms of the inhomogeneous Poisson model of Clifford & Ibbotson 2000 (Vis Neurosci
// 17:207, doi:10.1017/s0952523800172037; mammalian motion neurons) is a precedent for the
// form, not the value.
inline constexpr double kAfferentDeadTimeMs = 1.0;
inline constexpr double kAfferentMaxDuty = 0.9;  // r tau cap

// The channel a per-afferent label belongs to: `<channel>@<digits>` -> `<channel>`; any other
// label is its own channel.
inline std::string afferent_base(const std::string &label) {
  const std::size_t at = label.rfind('@');
  if (at == std::string::npos || at == 0 || at + 1 >= label.size() ||
      label.find_first_not_of("0123456789", at + 1) != std::string::npos)
    return label;
  return label.substr(0, at);
}

// FeCO afferent kind label gaps (the input side of the BANC label-gap rule, vendor/se/LOCAL_CHANGES.md;
// coordinator 24 Dec). The female's (BANC v888) FeCO afferents carry their kind (claw / hook / club)
// from BANC cell_sub_class; an unspecified leg chordotonal afferent is imported as a TiTa CO channel.
// An afferent is moved to another kind only on homology evidence that is not seeded by the label
// under test (target/flyc/scripts/feco_homology.py): its output profile by postsynaptic cell type
// (side-free) against the MIRROR leg's kind centroids is nearest the new kind by a cosine margin
// >= 0.4, and a label-free k-means (k 3) on its own leg's identity-level profiles puts it in a
// cluster of that kind. The threshold is set by the front legs, whose kind counts are symmetric:
// at 0.4, 0 of 109 (lf) and 1 of 96 (rf) labelled afferents disagree with their label (the rf one
// is row 6; the rule is applied the same on every leg). The direction (claw / hook flexion or
// extension) is the nearer of the mirror leg's direction centroids (feco_relabel_plan.py; every
// row's margin >= 0.38), and the set point the least occupied of that field's channels (ties: the
// lowest), as the importer's id-order deal balances them. No neuron is added or dropped; the input
// index keeps its afferent, only the encoder it hears changes. Evidence per row: kind margin,
// cluster, direction scores. Male (maleCNS): no relabel (its labels are not tested here).
struct AfferentRelabel {
  const char *root_id;
  const char *from;  // the channel base the import gave it
  const char *to;    // the channel base it hears instead
  const char *evidence;
};
inline constexpr std::array<AfferentRelabel, 10> kAfferentRelabels = {{
    {"720575941562182695", "dros_s_co_lf_tita_flex", "dros_s_feco_lf_club_2",
     "unspecified -> club: margin 0.534 vs rf centroids, cluster club"},
    {"720575941428331860", "dros_s_co_rf_tita_flex", "dros_s_feco_rf_club_2",
     "unspecified -> club: margin 0.608 vs lf centroids, cluster club"},
    {"720575941491397833", "dros_s_co_rf_tita_ext", "dros_s_feco_rf_club_0",
     "unspecified -> club: margin 0.408 vs lf centroids, cluster club"},
    {"720575941533709860", "dros_s_co_rf_tita_ext", "dros_s_feco_rf_club_1",
     "unspecified -> club: margin 0.529 vs lf centroids, cluster club"},
    {"720575941555101850", "dros_s_co_rf_tita_ext", "dros_s_feco_rf_club_2",
     "unspecified -> club: margin 0.576 vs lf centroids, cluster club"},
    {"720575941663343160", "dros_s_feco_rf_hook_flex_0", "dros_s_feco_rf_claw_flex_0",
     "hook -> claw: margin 0.513 vs lf centroids, cluster claw; flexion 0.79 vs extension 0.52"},
    {"720575941652417236", "dros_s_feco_lh_claw_ext_2", "dros_s_feco_lh_hook_ext_1",
     "claw -> hook: margin 0.418 vs rh centroids, cluster hook; extension 0.63 vs flexion 0.15"},
    {"720575941611812170", "dros_s_co_rh_tita_ext", "dros_s_feco_rh_claw_flex_2",
     "unspecified -> claw: margin 0.524 vs lh centroids, cluster claw; flexion 0.89 vs extension 0.28"},
    {"720575941464963341", "dros_s_feco_rh_hook_ext_1", "dros_s_feco_rh_claw_flex_0",
     "hook -> claw: margin 0.523 vs lh centroids, cluster claw; flexion 0.88 vs extension 0.33"},
    {"720575941464986381", "dros_s_feco_rh_hook_ext_0", "dros_s_feco_rh_claw_flex_1",
     "hook -> claw: margin 0.545 vs lh centroids, cluster claw; flexion 0.83 vs extension 0.20"},
}};

// The channel base a per-afferent label is heard on: afferent_base(), or the relabel row's `to`
// when the female label's cell id and import channel match a kAfferentRelabels row.
inline std::string heard_base(const std::string &label, bool male, bool *relabelled = nullptr) {
  const std::string base = afferent_base(label);
  if (relabelled)
    *relabelled = false;
  if (male || base == label)
    return base;
  const std::string id = label.substr(base.size() + 1);
  for (const auto &r : kAfferentRelabels)
    if (id == r.root_id && base == r.from) {
      if (relabelled)
        *relabelled = true;
      return r.to;
    }
  return base;
}

// 64-bit FNV-1a of a label (the renewal trains' seeds).
inline std::uint64_t label_hash64(const std::string &label) {
  std::uint64_t h = 1469598103934665603ull;
  for (unsigned char ch : label) {
    h ^= ch;
    h *= 1099511628211ull;
  }
  return h;
}

// ---------------------------------------------------------------------------------------
// Per-sex body constants (fly_sense_tables.hpp, from body_spec*.json and the PROTOs; the
// sex from the PROTO type, fly_body_is_male in fly_body.hpp).
inline const SenseBody &sense_body(bool male) { return kSenseBodies[male ? 1 : 0]; }
// The body's weight in the model (N): real mass x S^3 (D3: real density) x g.
inline double body_weight_model_n(bool male) {
  return sense_body(male).mass_real_g * 1e-3 * std::pow(kBodyScale, 3.0) * 9.81;
}
// The terminalia: the last kTerminaliaFraction of the abdomen collider's length (estimate,
// D56: the female's ovipositor taste site lies 10 % of the length from the tip).
inline constexpr double kTerminaliaFraction = 0.15;
// True if a point on the abdomen (abdomen frame, model m) lies on the terminalia.
inline bool terminalia_point(const double local[3], bool male) {
  const SenseBody &b = sense_body(male);
  double s = 0.0;
  for (int i = 0; i < 3; ++i)
    s += (local[i] - b.abdomen_capsule_centre[i]) * b.abdomen_capsule_axis[i];
  return s > b.abdomen_capsule_half_length * (1.0 - 2.0 * kTerminaliaFraction);
}

// Taste dose-responses (normalised activation 0..1) per GRN class. Concentrations mol/L.
// Sources: Dahanukar et al. 2007 (sugar sensitivity, Gr5a/Gr64f); Jiao et al. 2008; Moon et
// al. 2006, Lee et al. 2009 (bitter, Gr33a/Gr66a); Cameron et al. 2010, Chen et al. 2010
// (water, ppk28); Zhang et al. 2013, Jaeger et al. 2018, McDowell et al. 2022 (low and high
// salt: Ir76b/Ir56b sweet cells, Ppk23-glut/Ir7c); Masek & Keene 2013, Ahn et al. 2017
// (fatty acids); Fischler et al. 2007 (carbonation); Ganguly et al. 2017 (amino acids,
// Ir76b); Xiao et al. 2022 (Ir47a, heavy metals); Thistle et al. 2012, Toda et al. 2012,
// Vijayan et al. 2014 (ppk23/ppk25 contact pheromones); Koh et al. 2014 (Ir52c/d).
enum class GrnKind {
  sugar_gr5a,
  sugar_gr64f,
  bitter,
  water,
  high_salt,
  ir94e,
  ir47a,
  fatty,
  ir76b,
  ppk23_male_chc,
  ppk25_female_chc,
  ir52,
  ir52cd,
};

inline double bitter_dose(const SubstanceTable &s) {
  const auto &c = s.c;
  return c[kCaffeine] / 5e-3 + c[kDenatonium] / 1e-3 + c[kQuinine] / 5e-4 + c[kBerberine] / 5e-4 +
         c[kLobeline] / 5e-4 + c[kStrychnine] / 1e-3 + c[kCoumarin] / 5e-3;
}
inline double osmolarity(const SubstanceTable &s) {
  const auto &c = s.c;
  double osm = 2.0 * (c[kNaCl] + c[kKCl]);
  for (int i : {kSucrose, kGlucose, kFructose, kTrehalose, kMaltose, kAminoAcids})
    osm += c[static_cast<std::size_t>(i)];
  return osm;
}

// Activation of one GRN class by a surface; `ec50_scale` spreads the EC50 across the members
// of a range-fractionated group (sensillum heterogeneity).
inline double grn_activation(GrnKind kind, const SubstanceTable &s, double ec50_scale = 1.0) {
  const auto &c = s.c;
  const double e = std::max(1e-6, ec50_scale);
  const double bitter = bitter_dose(s);
  // bitter compounds inhibit the sugar cells directly (Meunier et al. 2003; French et al. 2015)
  const double bitter_block = 1.0 / (1.0 + 0.5 * bitter);
  switch (kind) {
    case GrnKind::sugar_gr5a: {
      const double x = c[kSucrose] / 0.03 + c[kTrehalose] / 0.05 + c[kGlucose] / 0.15 +
                       c[kMaltose] / 0.05 + c[kFructose] / 0.3;
      return hill(x / e, 1.5) * bitter_block;
    }
    case GrnKind::sugar_gr64f: {
      const double x = c[kSucrose] / 0.03 + c[kFructose] / 0.08 + c[kGlucose] / 0.12 +
                       c[kMaltose] / 0.05 + c[kTrehalose] / 0.1;
      // low salt through Ir56b/Ir76b in the sweet cells, suppressed at high salt
      const double na = c[kNaCl];
      const double low_salt = 0.6 * hill(na / 0.05, 2.0) * (1.0 - hill(na / 0.3, 3.0));
      return std::min(1.0, hill(x / e, 1.5) + low_salt) * bitter_block;
    }
    case GrnKind::bitter: {
      const double high_na = std::max(0.0, c[kNaCl] + c[kKCl] - 0.1) / 0.4;
      return hill((bitter + high_na) / e, 1.2);
    }
    case GrnKind::water: {
      if (c[kWater] < 0.5)
        return 0.0;
      // ppk28: activated by low osmolarity, half-inhibited near 0.15 Osm
      return 1.0 / (1.0 + std::pow(osmolarity(s) / (0.15 * e), 1.5));
    }
    case GrnKind::high_salt:
      return hill((c[kNaCl] + c[kKCl]) / (0.3 * e), 2.5);
    case GrnKind::ir94e:
      return std::min(1.0, 0.5 * hill(c[kNaCl] / (0.1 * e), 1.5) +
                               hill(c[kAminoAcids] / (0.05 * e), 1.0) * 0.5);
    case GrnKind::ir47a:
      return hill((c[kCopper] + c[kZinc]) / (1e-3 * e), 1.0);
    case GrnKind::fatty:
      return std::min(1.0, hill(c[kHexanoicAcid] / (8e-3 * e), 1.5) +
                               hill(c[kCo2Aqueous] / (0.01 * e), 1.0));
    case GrnKind::ir76b:
      return std::min(1.0, hill(c[kAminoAcids] / (0.025 * e), 1.0) +
                               0.5 * hill(c[kNaCl] / (0.05 * e), 2.0));
    case GrnKind::ppk23_male_chc:
      return hill(c[kChc7T] / (0.3 * e), 1.5);
    case GrnKind::ppk25_female_chc:
      return hill(c[kChc711HD] / (0.3 * e), 1.5);
    case GrnKind::ir52:
      return hill(c[kChc711HD] / (0.5 * e), 1.0);
    case GrnKind::ir52cd:
      return hill(c[kChc711HD] / (0.3 * e), 1.5);
  }
  return 0.0;
}

// ---------------------------------------------------------------------------------------
// Channel kinds (one per receptor model).
enum class Organ {
  none,     // label not in the table: silent
  absent,   // in the table, but this body lacks the organ (male-only on a female): silent
  feco_claw,
  feco_hook,
  feco_club,
  hair_plate,     // tonic limit detector on a joint
  leg_co,         // TiTa chordotonal organ, tonic set point
  cs_joint,       // campaniform field, strain from a joint moment
  cs_tarsus,      // tarsal campaniform field, tarsal bending
  bristle_ra,     // rapidly adapting contact
  bristle_sa,     // slowly adapting contact
  grn,
  prost_hp,       // prosternal hair plate (neck)
  neck_co,
  jo,
  oral_touch,     // labellum oral surface touch with the lobe open
  pharynx_mech,   // fluid flow
  haltere_beat,
  haltere_rate,
  haltere_co,
  wing_cs,
  wing_co,
  tegula_cs,
  tegula_co,
  tegula_hp,
  notum_cs,
  abdomen_pp,
  orn,
  hygro,
  photoreceptor,
};

enum class ContactSite {
  none,
  leg_coxa,
  leg_femur,
  leg_tibia,
  leg_tarsus,      // either tarsal solid
  leg_tarsus_tip,  // the distal tarsus (tarsal tip / pulvillus area)
  leg_ta1,
  head,
  eye,
  labellum,
  haustellum,
  thorax,
  abdomen,
  terminalia,
};

struct SenseChannel {
  std::string label;
  Organ organ = Organ::none;
  int group = -1;
  int k = 0, n = 1;
  int leg = -1;   // 0..5
  int side = 0;   // 0 left, 1 right
  int dof = -1;   // kDofs index (joint organs)
  int sign = 1;   // preferred direction on the joint / axis
  double lo = 0.0, hi = 0.0;  // set point / threshold parameters
  ContactSite site = ContactSite::none;
  int taste_site = 0;  // 0 ta1, 1 ta2-5, 2 labellum, 3 labellum pegs, 4 pharynx
  GrnKind grn = GrnKind::sugar_gr5a;
  int axis = 0;        // haltere axis 0 pitch 1 roll 2 yaw; JO zone; receptor class
  int odour = 0;
  int ommatidium = -1;
  int receptor = 0;    // photoreceptor 0 R1-6, 1 R7, 2 R8
  double r_max = 100.0;  // Hz
  double r_spont = 0.0;  // Hz
  // state
  double phase = 0.0;
  // the first channel with the same base label (per-afferent labels share one transduction;
  // -1: this channel transduces its own stimulus)
  int leader = -1;
  double rate = 0.0;    // Hz, this basic step's rate (leaders)
  // renewal trains: integrated hazard, its spike threshold (Exp(1)), dead time left (real s),
  // random state
  double hazard = 0.0, budget = 1.0, dead_s = 0.0;
  std::uint64_t rng = 0;
  double a = 0.0;      // adaptation / slow state
  double b = 0.0;      // second state (onset time, previous value, high-pass)
  bool prev_contact = false;
  bool latched = false;
  std::uint64_t count = 0;
};

inline std::vector<std::string> split_tokens(const std::string &s) {
  std::vector<std::string> out(1);
  for (char ch : s) {
    if (ch == '_')
      out.emplace_back();
    else
      out.back().push_back(ch);
  }
  return out;
}

inline int leg_token(const std::string &t) {
  for (int i = 0; i < 6; ++i)
    if (t == kLegPrefix[i])
      return i;
  return -1;
}

// Webots-coordinate deflection window of a DOF: (neutral, toward max, toward min).
inline double dof_span(int dof, int sign) {
  const auto &d = kDofs[dof];
  return sign > 0 ? d.max_rad - d.neutral_rad : d.neutral_rad - d.min_rad;
}

// Real fly time per model ms.
inline double real_seconds(double dt_model_ms) { return dt_model_ms * 1e-3 / time_stretch(); }

// FNV-1a of the label: the spike phase seed (deterministic, desynchronised channels).
inline double label_phase(const std::string &label) {
  std::uint32_t h = 2166136261u;
  for (unsigned char ch : label) {
    h ^= ch;
    h *= 16777619u;
  }
  return (h % 100000u) / 100000.0;
}

// Antenna geometry (NeuroMechFly v2 rigging.yaml, left; the right is its mirror): the
// funiculus (a3) turns about the pedicel-funiculus axis; the arista base gives its lever.
// The push direction is the force direction that turns a3 toward the head (+, zone C) or
// away from it (-, zone E); which zone is which is unverified (D47).
struct AntennaGeometry {
  std::array<double, 3> axis{};
  std::array<double, 3> push{};
};
inline AntennaGeometry antenna_geometry(int side) {
  const double w = 0.9623, x = 0.2613, y = 0.0729, z = -0.0194;  // l_pedicel quat
  const double n = std::sqrt(w * w + x * x + y * y + z * z);
  const double qw = w / n, qx = x / n, qy = y / n, qz = z / n;
  const double r[3][3] = {
      {1 - 2 * (qy * qy + qz * qz), 2 * (qx * qy - qz * qw), 2 * (qx * qz + qy * qw)},
      {2 * (qx * qy + qz * qw), 1 - 2 * (qx * qx + qz * qz), 2 * (qy * qz - qx * qw)},
      {2 * (qx * qz - qy * qw), 2 * (qy * qz + qx * qw), 1 - 2 * (qx * qx + qy * qy)}};
  const double fun[3] = {0.051, -0.000563, -0.0441};   // l_funiculus in the pedicel frame
  const double ari[3] = {0.0198, 0.0539, -0.0683};     // l_arista in the funiculus frame
  std::array<double, 3> a{}, u{};
  for (int i = 0; i < 3; ++i) {
    a[i] = r[i][0] * fun[0] + r[i][1] * fun[1] + r[i][2] * fun[2];
    u[i] = r[i][0] * ari[0] + r[i][1] * ari[1] + r[i][2] * ari[2];
  }
  auto unit = [](std::array<double, 3> v) {
    const double m = std::sqrt(v[0] * v[0] + v[1] * v[1] + v[2] * v[2]);
    for (auto &c : v)
      c /= std::max(1e-12, m);
    return v;
  };
  a = unit(a);
  // push = axis x lever: a force along it turns the arista about the axis
  std::array<double, 3> p{a[1] * u[2] - a[2] * u[1], a[2] * u[0] - a[0] * u[2],
                          a[0] * u[1] - a[1] * u[0]};
  p = unit(p);
  if (side == 1) {
    // mirror in the sagittal plane (y -> -y). The push is a force direction (a polar
    // vector): the right antenna's push toward the head is the mirror image of the left's,
    // so a mirror-symmetric stimulus (gravity, air from the front) deflects both funiculi
    // the same way and a head roll deflects them oppositely. The axis is mirrored as a
    // line only (its sign is not used).
    a[1] = -a[1];
    p = {p[0], -p[1], p[2]};
  }
  return {a, p};
}

// Near-field sound in Johnston's organ. The funiculus and arista rotate together about the
// funiculus axis (Göpfert & Robert 2002 J Exp Biol 205:1199), so the receiver takes the
// particle velocity along antenna_geometry().push. Zones A and B take sound and vibration,
// C and E static deflection, D both (Matsuo et al. 2014 Front Physiol 5:179). Bands
// (log-Gaussian in octaves): A broad, maximal over 100-1,200 Hz (Ishikawa et al. 2017 Front
// Neural Circuits 11:46); B low, centred on the sine-song carrier (~150 Hz); D low (its
// tuning is unknown).
// A/B sensitivity (r17), particle velocity at the best frequency, two members per zone (the
// JON types split the dynamic range: Patella & Wilson 2018 Curr Biol 28:1189, PMID 29657118,
// doi:10.1016/j.cub.2018.02.074):
//   - the population reaches half its maximum at 1 mm/s [M: the A/B generator current is
//     half-maximal at 1e-3 m/s at 100 Hz, Lehnert et al. 2013 Neuron 77:115, PMID 23312520,
//     doi:10.1016/j.neuron.2012.11.030, as given by Azevedo & Wilson 2017 Neuron 96:446,
//     PMID 28943231, doi:10.1016/j.neuron.2017.09.004];
//   - and 90 % at 3 mm/s [E: A/B calcium responses saturate within the 0.25-2 mm/s tested,
//     Clemens et al. 2018 Nat Commun 9:134, PMID 29317624, doi:10.1038/s41467-017-02453-9];
//   - the low member responds (5 % of its maximum) at 0.06 mm/s [M: the lowest intensity that
//     elicited a response, 5.7e-5 m/s at 300 Hz, Lehnert 2013; 5 % as "a response" is E], on a
//     shallow curve (Hill n 1.2 [E]: Patella & Wilson's most sensitive type gave a 2-fold
//     response to an 8-fold amplitude), the high member on the n = 3 of the other organs [E].
//   Fitted to those three points: half-maximum 0.698 and 1.155 mm/s.
//   Yorozu et al. 2009's 11 mm/s (Nature 458:201, PMID 19279637, doi:10.1038/nature07843) is
//   the level that "maximally activated" A/B in a frequency-tuning figure, not a measured
//   saturation; it is the high end of the sensitivity range (NM_FLY_JO_SAT_MM_S, default 3:
//   every half-maximum scales by SAT / 3).
inline constexpr double kJoAbHalfMmS[2] = {0.698, 1.155};  // low, high member, at SAT 3 mm/s
inline constexpr double kJoAbHill[2] = {1.2, 3.0};
inline constexpr double kJoAbFittedSatMmS = 3.0;
// Zone D keeps the r16 scale (x = 0.4 per mm/s; its sensitivity is unknown).
inline constexpr double kJoSoundPerMmS = 0.4;
// The own wingbeat's vibration of the antenna while the own wings stroke (jo_rate: in.beating
// follows FlyWings::flying(), r16 [M: in flight JO follows the wingbeat, Mamiya & Dickinson 2015
// J Neurosci 35:7977, PMID 25995481, doi:10.1523/JNEUROSCI.0034-15.2015]), in the same
// particle-velocity units: 2.5 mm/s at full power, the r16 drive (1 / 0.4) [E].
inline constexpr double kJoOwnBeatMmS = 2.5;
// Phasic A/B (r17): an adaptation state follows each member's response with tau 20 ms
// [E from M: CAP intensity adaptation "on the order of 5-20 ms", recovery within ~30 ms, neural,
// not mechanical, Clemens 2018; the transducer regains sensitivity "within 27 ms", Lehnert
// 2013] and takes kJoAbAdaptFraction = 0.5 of it away, so a sustained tone settles at half
// its onset response [E from M: the antennal-nerve sound-evoked potential falls from onset to
// steady state to 0.51-0.56 of it at 200 Hz, 90-98 dB, 0.27-0.70 over 100-400 Hz, Pézier &
// Blagburn 2013 PLoS One 8:e71419 Tables 1-2, PMID 23940751, doi:10.1371/journal.pone.0071419;
// range 0.3-0.75]. Clemens 2018's adaptation is divisive (the steady state is nearly
// intensity-invariant); the subtractive form on the saturating drive is the simpler
// approximation [E], exact at one operating level. NM_FLY_JO_ADAPT_TAU_MS (default 20) for
// the sensitivity runs (5 and 50). The earlier 50-200 ms window matched calcium-indicator
// kinetics (Yorozu 2009 imaged at 6.1 frames/s), not JON adaptation.
inline constexpr double kJoAbAdaptTauMs = 20.0;
inline constexpr double kJoAbAdaptFraction = 0.5;
inline double jo_env(const char *name, double fallback) {
  const char *v = std::getenv(name);
  if (!v || !*v)
    return fallback;
  const double x = std::atof(v);
  return x > 0.0 ? x : fallback;
}
inline double jo_ab_saturation_mm_s() { return jo_env("NM_FLY_JO_SAT_MM_S", kJoAbFittedSatMmS); }
inline double jo_ab_adapt_tau_s() { return 1e-3 * jo_env("NM_FLY_JO_ADAPT_TAU_MS", kJoAbAdaptTauMs); }
inline double jo_band_gain(char zone, double hz) {
  if (!(hz > 0.0))
    return 0.0;
  double centre = 0.0, sigma_oct = 1.0;
  switch (zone) {
    case 'a':
      centre = 350.0;
      sigma_oct = 1.3;
      break;
    case 'b':
      centre = 150.0;
      sigma_oct = 1.0;
      break;
    case 'd':
      centre = 100.0;
      sigma_oct = 1.2;
      break;
    default:
      return 0.0;
  }
  const double oct = std::log2(hz / centre) / sigma_oct;
  return std::exp(-0.5 * oct * oct);
}

// ---------------------------------------------------------------------------------------
class FlySenses {
 public:
  FlySenses() = default;

  // The head-frame unit gravity of the upright rest posture (JO zero, r17): the world gives
  // the direction of the thorax's own down axis in the head frame of the neutral pose, so
  // it does not depend on where the fly is placed (floor, wall or ceiling).
  void set_upright_gravity(const std::array<double, 3> &g) { gravity_upright_ = g; }
  const std::array<double, 3> &upright_gravity() const { return gravity_upright_; }

  // Resolves the network's sensory labels against the organ table. `male`: the body is the
  // male variant (male-only organs exist).
  void configure(const std::vector<std::string> &labels, bool male) {
    male_ = male;
    channels_.clear();
    channels_.reserve(labels.size());
    unknown_.clear();
    absent_.clear();
    std::unordered_map<std::string, int> first;
    relabelled_ = 0;
    for (const auto &label : labels) {
      channels_.push_back(resolve(label));
      auto &ch = channels_.back();
      if (ch.organ == Organ::none)
        unknown_.push_back(label);
      else if (ch.organ == Organ::absent)
        absent_.push_back(label);
      // per-afferent labels of one channel: the first transduces, the others follow it (a
      // relabelled afferent follows the channel it hears, kAfferentRelabels)
      bool moved = false;
      const std::string base = heard_base(label, male_, &moved);
      relabelled_ += moved ? 1 : 0;
      if (base != label && ch.organ != Organ::photoreceptor) {
        const auto [it, fresh] = first.emplace(base, static_cast<int>(channels_.size() - 1));
        if (!fresh)
          ch.leader = it->second;
      }
      seed_train(ch);
    }
    primed_ = false;
    eye_primed_ = {false, false};
    eye_prime_now_ = {false, false};
    if (!eye_custom_)
      for (auto &p : eye_pale_) {
        p.resize(static_cast<std::size_t>(kOmmatidiumCount));
        for (int i = 0; i < kOmmatidiumCount; ++i)
          p[static_cast<std::size_t>(i)] = kOmmatidia[i].pale ? 1 : 0;
      }
    for (std::size_t s = 0; s < 2; ++s)
      lum_[s].assign(eye_pale_[s].size() * 3, 0.0f);
    // an eye channel whose ommatidium this fly's eye does not have sees nothing
    for (auto &ch : channels_)
      if (ch.organ == Organ::photoreceptor && ch.ommatidium >= 0 && ch.side >= 0 && ch.side < 2 &&
          static_cast<std::size_t>(ch.ommatidium) >= eye_pale_[static_cast<std::size_t>(ch.side)].size())
        ch.ommatidium = -1;
    pr_.clear();
    pr_index_.assign(channels_.size(), -1);
    pr_acc_s_ = 0.0;
    if (pr_io_ == PhotoreceptorIo::graded)
      for (std::size_t c = 0; c < channels_.size(); ++c)
        if (channels_[c].organ == Organ::photoreceptor && channels_[c].ommatidium >= 0) {
          pr_index_[c] = static_cast<int>(pr_.size());
          pr_.emplace_back();
          pr_.back().slow = channels_[c].receptor == 0 ? 1.0 : kPrInnerSlow;
        }
  }

  // This fly's eye lattice (LOCAL_CHANGES.md): the pale flag of every ommatidium of each eye
  // (0 left, 1 right); the vector sizes are the ommatidium counts. Set before configure();
  // without it both eyes are the compiled NeuroMechFly table (kOmmatidia).
  void set_eye_ommatidia(std::array<std::vector<char>, 2> pale) {
    eye_pale_ = std::move(pale);
    eye_custom_ = true;
  }
  std::size_t eye_ommatidia(int side) const { return eye_pale_[static_cast<std::size_t>(side)].size(); }

  // Photoreceptor I/O mode; set before configure() (spike by default). Graded mode counts
  // absorbed photons (shot noise) unless `photon_noise` is false; `seed` sets the counts.
  void set_photoreceptor_io(PhotoreceptorIo mode, bool photon_noise = true,
                            std::uint64_t seed = 0x5eedull) {
    pr_io_ = mode;
    pr_noise_on_ = photon_noise;
    pr_noise_.state = seed;
  }
  bool photon_noise() const { return pr_noise_on_; }
  PhotoreceptorIo photoreceptor_io() const { return pr_io_; }
  // Spike trains of the spiking channels (phase by default); `seed` mixes into every
  // label's renewal stream. Set before configure().
  void set_afferent_trains(AfferentTrains mode, std::uint64_t seed = 0) {
    trains_ = mode;
    trains_seed_ = seed;
  }
  AfferentTrains afferent_trains() const { return trains_; }
  // Channels that share another channel's transduction (per-afferent labels).
  std::size_t followers() const {
    return static_cast<std::size_t>(
        std::count_if(channels_.begin(), channels_.end(), [](const SenseChannel &c) { return c.leader >= 0; }));
  }
  // Whether channel i carries a graded level (0..255) in take() rather than a spike bit.
  bool graded_channel(std::size_t i) const { return i < pr_index_.size() && pr_index_[i] >= 0; }
  std::size_t graded_count() const { return pr_.size(); }
  // Graded photoreceptor state of channel i (nullptr for a spiking channel).
  const GradedPhotoreceptor *photoreceptor(std::size_t i) const {
    return graded_channel(i) ? &pr_[static_cast<std::size_t>(pr_index_[i])] : nullptr;
  }

  std::size_t size() const { return channels_.size(); }
  const std::vector<SenseChannel> &channels() const { return channels_; }
  const std::vector<std::string> &unknown() const { return unknown_; }
  const std::vector<std::string> &absent() const { return absent_; }
  std::size_t mapped() const { return channels_.size() - unknown_.size() - absent_.size(); }
  // Afferents heard on another channel than the import's (kAfferentRelabels), this configure().
  std::size_t relabelled() const { return relabelled_; }
  bool male() const { return male_; }
  // Channels per modality (CSV modality column up to its ':') among the mapped ones.
  std::map<std::string, std::size_t> modality_counts() const {
    std::map<std::string, std::size_t> m;
    for (const auto &ch : channels_)
      if (ch.group >= 0 && ch.organ != Organ::absent) {
        const std::string mod = kSenseGroups[ch.group].modality;
        ++m[mod.substr(0, mod.find(':'))];
      }
    return m;
  }

  // One basic step: transduce, then integrate each channel's spike train.
  void update(const FlySenseInput &in) {
    const double dt = real_seconds(in.dt_model_ms);
    eye_prime_now_ = {false, false};
    if (in.eye_frame) {
      for (int s = 0; s < 2; ++s)
        if (in.eye_rgb[s]) {
          eye_prime_now_[static_cast<std::size_t>(s)] = !eye_primed_[static_cast<std::size_t>(s)];
          eye_primed_[static_cast<std::size_t>(s)] = true;
        }
      for (int s = 0; s < 2; ++s)
        if (in.eye_rgb[s])
          for (std::size_t i = 0; i < eye_pale_[static_cast<std::size_t>(s)].size(); ++i) {
            const float *rgb = in.eye_rgb[s] + 3 * i;
            const bool pale = eye_pale_[static_cast<std::size_t>(s)][i] != 0;
            // R1-6 Rh1 broadband; R7 UV (pale Rh3 / yellow Rh4): no UV in the renderer, the
            // blue channel stands in; R8 pale Rh5 blue / yellow Rh6 green
            lum_[s][static_cast<std::size_t>(3 * i)] = 0.5f * (rgb[1] + rgb[2]);
            lum_[s][static_cast<std::size_t>(3 * i + 1)] = rgb[2];
            lum_[s][static_cast<std::size_t>(3 * i + 2)] = pale ? rgb[2] : rgb[1];
          }
    }
    // the first update relaxes every adaptation state to its target (long time step)
    const double dt_adapt = primed_ ? dt : 1e3;
    primed_ = true;
    if (!pr_.empty())
      update_photoreceptors(dt);
    for (std::size_t c = 0; c < channels_.size(); ++c) {
      if (pr_index_[c] >= 0)
        continue;  // graded: no spike train
      auto &ch = channels_[c];
      double rate;
      if (ch.leader >= 0) {
        rate = channels_[static_cast<std::size_t>(ch.leader)].rate;
      } else {
        rate = std::max(0.0, transduce(ch, in, dt_adapt));
        ch.rate = rate;
      }
      if (trains_ == AfferentTrains::renewal) {
        renewal_step(ch, rate, dt);
        continue;
      }
      ch.phase += rate * dt;
      if (ch.phase >= 1.0) {
        const double spikes = std::floor(ch.phase);
        ch.phase -= spikes;
        ch.count += static_cast<std::uint64_t>(spikes);
        ch.latched = true;
      }
    }
  }

  // One basic step of a renewal train (AfferentTrains::renewal): dead time first, then the
  // hazard r / (1 - r tau) integrated towards the spike threshold; the dead time of a spike
  // runs from its crossing within the step.
  static void renewal_step(SenseChannel &ch, double rate, double dt) {
    const double tau = kAfferentDeadTimeMs * 1e-3;
    double t = dt;
    if (ch.dead_s > 0.0) {
      const double d = std::min(ch.dead_s, t);
      ch.dead_s -= d;
      t -= d;
    }
    if (!(t > 0.0) || !(rate > 0.0))
      return;
    const double r = std::min(rate, kAfferentMaxDuty / tau);
    const double h = r / (1.0 - r * tau);
    ch.hazard += h * t;
    if (ch.hazard < ch.budget)
      return;
    const double after = (ch.hazard - ch.budget) / h;  // time since the crossing
    ch.count += 1;
    ch.latched = true;
    ch.hazard = 0.0;
    ch.budget = exp1(ch.rng);
    ch.dead_s = std::max(0.0, tau - after);
  }

  // Frame values in label order: 1 for each channel that fired since the previous take; a
  // graded photoreceptor channel carries its depolarisation as a level 0..255 (0 = dark
  // rest, 255 = +60 mV), so T must hold 0..255 (unsigned char or wider) in graded mode.
  template <typename T>
  void take(std::vector<T> &out) {
    out.resize(channels_.size());
    for (std::size_t i = 0; i < channels_.size(); ++i) {
      if (pr_index_[i] >= 0) {
        out[i] = T(std::lround(255.0 * pr_[static_cast<std::size_t>(pr_index_[i])].y));
        continue;
      }
      out[i] = channels_[i].latched ? T(1) : T(0);
      channels_[i].latched = false;
    }
  }

  // An Exp(1) draw from a splitmix64 stream.
  static double exp1(std::uint64_t &state) {
    std::uint64_t z = (state += 0x9e3779b97f4a7c15ull);
    z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ull;
    z = (z ^ (z >> 27)) * 0x94d049bb133111ebull;
    z ^= z >> 31;
    const double u = (static_cast<double>(z >> 11) + 0.5) * (1.0 / 9007199254740992.0);
    return -std::log(u);
  }
  // A renewal train's start: its stream from the label (and the set seed), the first
  // threshold drawn from it, so each train starts at its own random phase.
  void seed_train(SenseChannel &ch) const {
    ch.rng = label_hash64(ch.label) ^ (trains_seed_ * 0x9e3779b97f4a7c15ull);
    ch.hazard = 0.0;
    ch.dead_s = 0.0;
    ch.budget = exp1(ch.rng);
  }

  // Cumulative spike counts (probes).
  std::vector<std::uint64_t> counts() const {
    std::vector<std::uint64_t> c(channels_.size());
    for (std::size_t i = 0; i < channels_.size(); ++i)
      c[i] = channels_[i].count;
    return c;
  }

  // The organ a channel group (CSV `group`) resolves to; Organ::none for a class this model
  // does not know (public for tests).
  static Organ organ_of_group(const std::string &group) {
    SenseChannel ch;
    classify(ch, group);
    return ch.organ;
  }

  // Resolve one label (public for tests).
  SenseChannel resolve(const std::string &label) const {
    SenseChannel ch;
    ch.label = label;
    ch.phase = label_phase(label);
    const auto &index = sense_label_index();
    // a per-afferent label (`<channel>@<cell id>`) is its channel's afferent
    const auto it = index.find(heard_base(label, male_));
    if (it == index.end()) {
      // an eye with more ommatidia than the compiled table (a per-individual lattice,
      // set_eye_ommatidia): dros_s_eye_{l|r}_{id}_{r16|r7|r8} with id past the table joins
      // that eye's group; configure() leaves it dark if the eye has no such ommatidium
      const std::string pre = "dros_s_eye_";
      if (label.compare(0, pre.size(), pre) != 0 || label.size() < pre.size() + 6)
        return ch;
      const char side = label[pre.size()];
      const std::size_t us = label.find('_', pre.size() + 2);
      if ((side != 'l' && side != 'r') || label[pre.size() + 1] != '_' || us == std::string::npos)
        return ch;
      const std::string digits = label.substr(pre.size() + 2, us - pre.size() - 2);
      const std::string rec = label.substr(us + 1);
      if (digits.empty() || digits.size() > 6 ||
          digits.find_first_not_of("0123456789") != std::string::npos ||
          (rec != "r16" && rec != "r7" && rec != "r8"))
        return ch;
      const std::string group = std::string("eye_") + side + "_" + rec;
      for (int g = 0; g < kSenseGroupCount; ++g)
        if (group == kSenseGroups[g].group) {
          ch.group = g;
          ch.k = std::stoi(digits);
          ch.n = std::max(kSenseGroups[g].n_channels, ch.k + 1);
          classify(ch, kSenseGroups[g].group);
          return ch;
        }
      return ch;
    }
    ch.group = it->second.group;
    ch.k = it->second.k;
    ch.n = it->second.n;
    const SenseGroup &g = kSenseGroups[ch.group];
    if (!male_ && std::string(g.sex) == "male") {
      ch.organ = Organ::absent;
      return ch;
    }
    classify(ch, g.group);
    return ch;
  }

 private:
  static void classify(SenseChannel &ch, const std::string &group) {
    const auto t = split_tokens(group);
    const std::string &organ = t[0];
    const int leg = t.size() > 1 ? leg_token(t[1]) : -1;
    ch.leg = leg;
    if (leg >= 0)
      ch.side = leg_is_right(static_cast<Leg>(leg)) ? 1 : 0;
    // side-prefixed site token ("lprost", "rant", ...) or a bare side token ("l", "r")
    auto side_site = [&](const std::string &tok) -> std::string {
      if (tok == "l" || tok == "r") {
        ch.side = tok == "r";
        return "";
      }
      if (!tok.empty() && (tok[0] == 'l' || tok[0] == 'r')) {
        ch.side = tok[0] == 'r';
        return tok.substr(1);
      }
      return tok;
    };
    auto leg_dof = [&](const char *lf_dof) {
      return dof_index(std::string(kLegPrefix[leg]) + (lf_dof + 2));
    };
    const double kfrac = ch.n > 1 ? static_cast<double>(ch.k) / (ch.n - 1) : 0.0;
    if (organ == "feco" && leg >= 0) {
      ch.dof = leg_dof("lf_fti");
      const std::string kind = t[2];
      // FTi: + = flexion (musculoskeletal moment arms, body_spec.json)
      if (kind == "claw") {
        ch.organ = Organ::feco_claw;
        ch.sign = t[3] == "flex" ? 1 : -1;
        // Flexion- and extension-selective position tuning with no claw active near 90 deg
        // (Mamiya et al. 2018 Neuron 100:636-650, PMID 30293823, doi:10.1016/j.neuron.2018.09.009,
        // Results and Figure 5A, n = 10 flies: extension-tuned claw axons active between 90 and
        // 180 deg, flexion-tuned between ~90 and 18 deg; "Neither group was active in the middle
        // of the joint range, close to 90°"; Figure 7F-H: "Each cell responded to either flexion
        // or extension, but not both"). 90 deg is the same angle in their convention (180 =
        // extended) and in this one (flexion from straight). Each direction's set points tile
        // its own half of the joint range, from 90 deg to the joint limit (flexion 90-143,
        // extension 27-90 deg), by the same rule as before (set point k at (k + 1) / (n + 1)
        // of the half, slope width half the spacing), so at 90 deg the most sensitive channel
        // of each direction is at sigmoid(-2) of its maximum (14 Hz) and the others under 2 Hz.
        // Was (fix 2 of the roll diagnosis, 24 Dec): both directions tiled the whole range, about
        // 264 Hz summed over the 4 set points of each direction at 90 deg.
        const auto &d = kDofs[ch.dof];
        const double mid = 0.5 * kSensePi;
        const double half = std::max(1e-3, ch.sign > 0 ? d.max_rad - mid : mid - d.min_rad);
        const double f = (ch.k + 1.0) / (ch.n + 1.0);
        ch.lo = mid + ch.sign * f * half;
        ch.hi = half / (2.0 * (ch.n + 1));
        ch.r_max = 120.0;
      } else if (kind == "hook") {
        ch.organ = Organ::feco_hook;
        ch.sign = t[3] == "flex" ? 1 : -1;
        // Velocity threshold (real deg/s), the half-activation of the Hill law in transduce():
        // flexion 5, extension 50, from the hook models of Dallmann et al. 2025 (Nature
        // 647:445-453, PMID 40963018, doi:10.1038/s41586-025-09554-2), Methods, "Computational
        // models for predicting calcium signals in neurons": "For hook flexion neurons, we used a
        // threshold of -5 deg/s for the dataset from ref. 21 and -50 deg/s for our dataset ... to
        // account for a higher amount of tracking noise" (the 5 is the low-noise value; Extended
        // Data Fig. 2h: above -50 deg/s the model predicts the measured responses to slow
        // flexions); hook extension neurons, not tested in ref. 21, at +50 deg/s from their
        // ref. 22. These are chosen step thresholds of a calcium model, not measured afferent
        // thresholds; the extension value may carry the same tracking-noise allowance (open).
        // Both range-fractionated channels take the same value: the earlier 100 / 600 deg/s
        // pair had no source. With two channels both firing at slow speeds, the low-velocity
        // hook drive is about twice one channel's. Unchanged: Hill n 3, 200 Hz, tau 50 ms.
        ch.lo = (ch.sign > 0 ? 5.0 : 50.0) * kDegToRad;  // real rad/s
        ch.r_max = 200.0;
      } else {
        ch.organ = Organ::feco_club;
        static constexpr double kClub[3] = {50.0, 300.0, 1500.0};
        ch.lo = kClub[std::min(ch.k, 2)] * kDegToRad;
        ch.r_max = 200.0;
      }
      return;
    }
    if (organ == "hp" && leg >= 0) {
      ch.organ = Organ::hair_plate;
      const std::string a = t[2], b = t[3];
      if (a == "cx") {
        ch.dof = leg_dof("lf_thc_pitch");
        ch.sign = b == "pro" ? -1 : 1;  // ThC pitch: promotors drive it negative
      } else {
        ch.dof = leg_dof("lf_ctr_pitch");
        // tr_flex: CTr flexion (femur levation) = negative. tr_ext (v21, estimated): the
        // depression-limit counterpart, CTr extension (femur depression) = positive, with the
        // same set points on the neutral-to-max span (LOCAL_CHANGES.md)
        ch.sign = b == "ext" ? 1 : -1;
      }
      // two set points near the range limit (Pringle 1938; Dallmann et al. 2023, D47)
      ch.lo = ch.k == 0 ? 0.6 : 0.85;
      ch.r_max = 150.0;
      return;
    }
    if (organ == "co" && leg >= 0) {
      ch.organ = Organ::leg_co;
      ch.dof = leg_dof("lf_tita");
      // TiTa: + = flexion, as at the FTi (the PROTO gives both the axis 0 1 0 on a segment
      // along -z, and the musculoskeletal moment arms make + FTi flexion)
      ch.sign = t[3] == "flex" ? 1 : -1;
      ch.lo = 0.4;
      ch.r_max = 100.0;
      return;
    }
    if (organ == "cs" && leg < 0) {  // notum campaniform field (flight motor)
      ch.organ = Organ::notum_cs;
      side_site(t[1]);
      ch.r_max = 220.0;
      return;
    }
    if (organ == "cs" && leg >= 0) {
      const std::string f = t[2];
      ch.lo = ch.k == 0 ? 0.005 : 0.03;  // fraction of the joint's torque scale
      ch.r_max = 300.0;
      if (f == "ta") {
        ch.organ = Organ::cs_tarsus;
        ch.lo = ch.k == 0 ? 0.02 : 0.10;
        return;
      }
      ch.organ = Organ::cs_joint;
      if (f == "trd" || f == "trv") {
        ch.dof = leg_dof("lf_ctr_pitch");
        // body load pushes the femur up (flexion); the moment left to the cuticle is then
        // positive (depressors resisting): the dorsal field reads it, the ventral field the
        // opposite sign (Zill et al. 2012; Dinges et al. 2021)
        ch.sign = f == "trd" ? 1 : -1;
      } else if (f == "fe") {
        ch.dof = leg_dof("lf_ctr_roll");
        ch.sign = 0;  // both signs
      } else {
        ch.dof = leg_dof("lf_fti");
        ch.sign = 0;
      }
      return;
    }
    if (organ == "brs" || organ == "tbt") {
      if (leg >= 0) {
        const std::string seg = t[2];
        ch.organ = Organ::bristle_ra;
        ch.r_max = 300.0;
        if (organ == "tbt") {
          ch.site = ContactSite::leg_tarsus_tip;
        } else if (seg == "ta") {
          ch.site = ContactSite::leg_tarsus;
          if (ch.k == 1)
            ch.organ = Organ::bristle_sa;
        } else if (seg == "comb") {
          ch.site = ContactSite::leg_ta1;
        } else if (seg == "ti") {
          ch.site = ContactSite::leg_tibia;
        } else if (seg == "fe") {
          ch.site = ContactSite::leg_femur;
        } else {
          ch.site = ContactSite::leg_coxa;
        }
        return;
      }
      ch.organ = Organ::bristle_ra;
      ch.r_max = 300.0;
      const std::string site = side_site(t[1]);
      if (site == "head")
        ch.site = t.size() > 2 && t[2] == "eye" ? ContactSite::eye : ContactSite::head;
      else if (site == "lab")
        ch.site = ContactSite::labellum;
      else if (site == "haus")
        ch.site = ContactSite::haustellum;
      else if (site == "thx")
        ch.site = ContactSite::thorax;
      else if (site == "abd")
        ch.site = ContactSite::abdomen;
      else if (site == "term")
        ch.site = ContactSite::terminalia;
      return;
    }
    if (organ == "grn") {
      ch.organ = Organ::grn;
      ch.r_max = 50.0;
      ch.r_spont = 1.0;
      // spread EC50 across the members: x0.5 .. x2
      ch.lo = ch.n > 1 ? std::pow(4.0, kfrac) * 0.5 : 1.0;
      if (leg >= 0) {
        ch.taste_site = t[2] == "ta1" ? 0 : 1;
        const std::string cls = group.substr(group.find(t[2]) + t[2].size() + 1);
        if (cls == "sugar_gr5a")
          ch.grn = GrnKind::sugar_gr5a;
        else if (cls == "sugar_gr64f")
          ch.grn = GrnKind::sugar_gr64f;
        else if (cls == "bitter_gr33a")
          ch.grn = GrnKind::bitter;
        else if (cls == "ppk23")
          ch.grn = GrnKind::ppk23_male_chc;
        else if (cls == "ppk23_ppk25")
          ch.grn = GrnKind::ppk25_female_chc;
        else if (cls == "ir52")
          ch.grn = GrnKind::ir52;
        else if (cls == "ir52cd")
          ch.grn = GrnKind::ir52cd;
        else
          ch.organ = Organ::none;  // a class this model does not know: unmapped, reported
        return;
      }
      const std::string site = side_site(t[1]);
      const std::string last = t.back();
      if (site == "lab") {
        ch.taste_site = t[2] == "peg" ? 3 : 2;
      } else {
        ch.taste_site = 4;  // pharynx
      }
      if (last == "sugar")
        ch.grn = GrnKind::sugar_gr64f;
      else if (last == "water")
        ch.grn = GrnKind::water;
      else if (last == "bitter")
        ch.grn = GrnKind::bitter;
      else if (last == "hisalt")
        ch.grn = GrnKind::high_salt;
      else if (last == "ir94e")
        ch.grn = GrnKind::ir94e;
      else if (last == "ir47a")
        ch.grn = GrnKind::ir47a;
      else if (last == "fatty")
        ch.grn = GrnKind::fatty;
      else if (last == "ir76b")
        ch.grn = GrnKind::ir76b;
      else
        ch.organ = Organ::none;  // a class this model does not know: unmapped, reported
      return;
    }
    if (organ == "hp") {  // prosternal hair plates
      ch.organ = Organ::prost_hp;
      side_site(t[1]);
      const std::string ax = t[2];
      ch.r_max = 150.0;
      ch.lo = 0.3;  // fraction of the range toward the side
      if (ax == "yaw") {
        ch.dof = dof_index("neck_yaw");
        ch.sign = ch.side == 0 ? 1 : -1;  // + yaw turns the head left
      } else if (ax == "roll") {
        ch.dof = dof_index("neck_roll");
        ch.sign = ch.side == 0 ? -1 : 1;  // + roll lifts the left side
      } else {
        ch.dof = dof_index("neck_pitch");
        ch.sign = 1;  // + pitch = head down
      }
      return;
    }
    if (organ == "co") {  // neck chordotonal organ
      ch.organ = Organ::neck_co;
      side_site(t[1]);
      ch.lo = (ch.k == 0 ? 50.0 : 300.0) * kDegToRad;
      ch.r_max = 200.0;
      return;
    }
    if (organ == "jo") {
      ch.organ = Organ::jo;
      side_site(t[1]);
      ch.axis = t[2][0];  // zone letter
      ch.r_max = 200.0;
      switch (t[2][0]) {
        case 'a':
        case 'b':  // mm/s at the best frequency (kJoAbHalfMmS, scaled to the saturation)
          ch.lo = kJoAbHalfMmS[ch.k == 0 ? 0 : 1] * jo_ab_saturation_mm_s() / kJoAbFittedSatMmS;
          break;
        case 'c':
        case 'e':
          ch.lo = ch.k == 0 ? 0.3 : 1.5;  // deg
          break;
        case 'd':
          ch.lo = 0.3;
          break;
        default:
          ch.lo = 5.0;  // F: large deflection, deg
      }
      return;
    }
    if (organ == "tpt") {
      ch.organ = Organ::oral_touch;
      side_site(t[1]);
      ch.r_max = 150.0;
      return;
    }
    if (organ == "phm") {
      ch.organ = Organ::pharynx_mech;
      side_site(t[1]);
      ch.r_max = 150.0;
      return;
    }
    if (organ == "hal") {
      side_site(t[1]);
      ch.r_max = 220.0;
      if (t[2] == "co") {
        ch.organ = Organ::haltere_co;
      } else if (t[3] == "beat") {
        ch.organ = Organ::haltere_beat;
      } else {
        ch.organ = Organ::haltere_rate;
        const std::string ax = t[3], dir = t[4];
        ch.axis = ax == "pitch" ? 0 : ax == "roll" ? 1 : 2;
        // body frame x forward, y left, z up. Nose up = -wy; a roll toward the left side =
        // -wx; a yaw toward the left = +wz.
        if (ch.axis == 0)
          ch.sign = dir == "up" ? -1 : 1;
        else if (ch.axis == 1)
          ch.sign = (dir == "ipsi") == (ch.side == 0) ? -1 : 1;
        else
          ch.sign = (dir == "ipsi") == (ch.side == 0) ? 1 : -1;
        // Coriolis sensitivity: tens to hundreds of deg/s (Dickinson 1999; Fayyazuddin &
        // Dickinson 1996)
        ch.lo = (ch.k == 0 ? 100.0 : 800.0) * kDegToRad;
      }
      return;
    }
    if (organ == "wingb") {
      side_site(t[1]);
      ch.r_max = 220.0;
      if (t[2] == "cs") {
        ch.organ = Organ::wing_cs;
        ch.lo = ch.k == 0 ? 0.25 : 0.5;  // wing load / body weight
      } else {
        ch.organ = Organ::wing_co;
      }
      return;
    }
    if (organ == "teg") {
      side_site(t[1]);
      ch.r_max = 220.0;
      ch.organ = t[2] == "cs"   ? Organ::tegula_cs
                 : t[2] == "co" ? Organ::tegula_co
                                : Organ::tegula_hp;
      if (ch.organ == Organ::tegula_hp)
        ch.r_max = 100.0;  // tonic, the wing out of its rest fold
      return;
    }
    if (organ == "abdpp") {
      ch.organ = Organ::abdomen_pp;
      ch.dof = dof_index("abdomen_pitch");
      ch.sign = t[1] == "ext" ? 1 : -1;  // + pitch lifts the abdomen (extension)
      ch.lo = 0.3;
      ch.r_max = 100.0;
      return;
    }
    if (organ == "orn" || organ == "hrn") {
      const std::string site = side_site(t[1]);
      const std::string rec = t[2];
      ch.r_max = 200.0;
      ch.r_spont = 8.0;
      ch.taste_site = site == "palp" ? 1 : 0;  // 0 antenna, 1 palp
      // EC50s (dilution, or % CO2 above ambient) spread across the members; Hallem &
      // Carlson 2006 (Or42b, Or92a, Or59b, Or42a); Jones et al. 2007 (Gr21a/Gr63a, CO2);
      // Enjin et al. 2016, Knecht et al. 2017 (Ir68a moist, Ir40a dry)
      if (organ == "hrn") {
        ch.organ = Organ::hygro;
        ch.axis = rec == "ir68a" ? 0 : 1;
        ch.r_spont = 5.0;
        ch.r_max = 80.0;
        return;
      }
      ch.organ = Organ::orn;
      double base = 1e-6;
      if (rec == "or42b") {
        ch.odour = kEthylAcetate;
        base = 1e-7;
      } else if (rec == "or92a") {
        ch.odour = kDiacetyl;
        base = 1e-6;
      } else if (rec == "or59b") {
        ch.odour = kMethylAcetate;
        base = 1e-6;
      } else if (rec == "gr21a") {
        ch.odour = kCo2Gas;
        base = 0.5;
        ch.r_spont = 2.0;
      } else if (rec == "or67d") {
        // at1: the sensitive cVA channel (Kurtovic et al. 2007; Benton et al. 2007)
        ch.odour = kCva;
        base = 1e-6;
      } else if (rec == "or65a") {
        // at4: cVA only at high doses (Ejima et al. 2007; Liu et al. 2011), 30x less
        // sensitive than Or67d here (constant not measured: low confidence)
        ch.odour = kCva;
        base = 3e-5;
      } else {  // or42a (palp): ethyl and propyl acetate
        ch.odour = kEthylAcetate;
        base = 1e-6;
      }
      ch.lo = base * std::pow(10.0, ch.k * (rec == "gr21a" ? 0.6 : 1.0));
      return;
    }
    if (organ == "eye") {
      ch.organ = Organ::photoreceptor;
      side_site(t[1]);
      ch.receptor = t[2] == "r16" ? 0 : t[2] == "r7" ? 1 : 2;
      ch.ommatidium = ch.k;
      ch.r_max = 100.0;
      return;
    }
  }

  // Firing rate (Hz) of one channel this step.
  double transduce(SenseChannel &ch, const FlySenseInput &in, double dt) {
    switch (ch.organ) {
      case Organ::none:
      case Organ::absent:
        return 0.0;
      case Organ::feco_claw: {
        const double q = in.q ? in.q[ch.dof] : kDofs[ch.dof].neutral_rad;
        return ch.r_max * sigmoid(ch.sign * (q - ch.lo) / std::max(1e-6, ch.hi));
      }
      case Organ::feco_hook: {
        const double v = in.qdot ? ch.sign * in.qdot[ch.dof] : 0.0;
        // phasic: adapts to sustained velocity (tau 50 ms)
        const double drive = above(v, ch.lo);
        ch.a = relax(ch.a, drive, dt, 0.05);
        return ch.r_max * std::max(0.0, drive - 0.5 * ch.a);
      }
      case Organ::feco_club: {
        const double v = in.qdot ? in.qdot[ch.dof] : 0.0;
        // high-pass of the velocity (tau 20 ms): fast movement and vibration of the tibia,
        // and substrate vibration reaching the leg through the tarsus (the passive TaTa
        // joint's velocity, high-passed the same way; D56)
        ch.a = relax(ch.a, v, dt, 0.02);
        const double vt = ch.leg >= 0 ? in.tata_dot[static_cast<std::size_t>(ch.leg)] : 0.0;
        ch.b = relax(ch.b, vt, dt, 0.02);
        const double hp = std::max(std::abs(v - ch.a), std::abs(vt - ch.b));
        return ch.r_max * above(hp, ch.lo);
      }
      case Organ::hair_plate:
      case Organ::leg_co:
      case Organ::prost_hp:
      case Organ::abdomen_pp: {
        const double q = in.q ? in.q[ch.dof] : kDofs[ch.dof].neutral_rad;
        const double x = ch.sign * (q - kDofs[ch.dof].neutral_rad) /
                         std::max(1e-6, dof_span(ch.dof, ch.sign));
        return ch.r_max * sigmoid((x - ch.lo) / 0.05);
      }
      case Organ::cs_joint: {
        if (!in.q || !in.torque)
          return 0.0;
        const int i = ch.dof;
        const double qw = in.q[i] - joint_zero(i);
        const double qd_model = in.qdot ? in.qdot[i] / time_stretch() : 0.0;
        // the moment the joint's passive elements leave to the cuticle: external load
        // (and inertia), not free movement (Zill et al. 2004); this sex's joints
        const DofPassive &j = sense_body(male_).dofs[i];
        const double m = in.torque[i] - j.stiffness_model * qw - j.damping_model * qd_model;
        const double s = m / std::max(1e-12, j.max_torque_model);
        const double x = ch.sign == 0 ? std::abs(s) : ch.sign * s;
        return cs_rate(ch, x, dt);
      }
      case Organ::cs_tarsus: {
        const double x = std::abs(in.tata[static_cast<std::size_t>(ch.leg)]) / 0.36;
        return cs_rate(ch, x, dt);
      }
      case Organ::bristle_ra:
      case Organ::bristle_sa: {
        const bool c = contact(ch, in);
        if (c && !ch.prev_contact)
          ch.b = 0.0;  // onset
        ch.prev_contact = c;
        if (!c)
          return 0.0;
        ch.b += dt;
        if (ch.organ == Organ::bristle_ra)
          return ch.r_max * std::exp(-ch.b / 0.02) + 5.0;
        return 20.0 + 40.0 * std::exp(-ch.b / 2.0);
      }
      case Organ::grn: {
        const double h = grn_drive(ch, in);
        ch.a = relax(ch.a, h, dt, 1.0);
        return ch.r_spont + ch.r_max * (h + 1.5 * std::max(0.0, h - ch.a));
      }
      case Organ::neck_co: {
        if (!in.qdot)
          return 0.0;
        double w2 = 0.0;
        for (const char *m : {"neck_yaw", "neck_pitch", "neck_roll"}) {
          const int i = dof_index(m);
          w2 += in.qdot[i] * in.qdot[i];
        }
        return ch.r_max * above(std::sqrt(w2), ch.lo);
      }
      case Organ::jo:
        return jo_rate(ch, in, dt);
      case Organ::oral_touch: {
        const int lobe = ch.side;
        const bool open = lobe_open(in, lobe) > 0.3;
        return in.lobe_contact[static_cast<std::size_t>(lobe)] && open ? ch.r_max : 0.0;
      }
      case Organ::pharynx_mech:
        return ch.r_max * ingestion(in);
      case Organ::haltere_beat:
        return in.beating ? in.wingbeat_hz : 0.0;
      case Organ::haltere_co:
        return in.beating ? ch.r_max * std::clamp(in.wing_power, 0.0, 1.0) : 0.0;
      case Organ::haltere_rate: {
        if (!in.beating)
          return 0.0;
        const double w = ch.sign * in.omega_body[static_cast<std::size_t>(
                                       ch.axis == 0 ? 1 : ch.axis == 1 ? 0 : 2)];
        return ch.r_max * above(w, ch.lo);
      }
      case Organ::wing_cs: {
        if (!in.beating)
          return 0.0;
        const double x = in.wing_load_bw[static_cast<std::size_t>(ch.side)];
        return ch.r_max * above(x, ch.lo, 5.0);
      }
      case Organ::wing_co:
        return in.beating ? 100.0 * std::clamp(in.wing_amplitude[static_cast<std::size_t>(
                                                   ch.side)],
                                               0.0, 1.5)
                          : 0.0;
      case Organ::tegula_cs:
        return in.beating ? in.wingbeat_hz : 0.0;
      case Organ::tegula_co:
        return in.beating ? ch.r_max * std::clamp(in.wing_power, 0.0, 1.0) : 0.0;
      case Organ::tegula_hp:
        return ch.r_max * above(wing_out_of_fold(in, ch.side), 0.1, 4.0);
      case Organ::notum_cs:
        return in.beating ? in.wingbeat_hz : 0.0;
      case Organ::orn: {
        const auto &t = ch.taste_site == 1 ? in.palp_odour[static_cast<std::size_t>(ch.side)]
                                           : in.antenna_odour[static_cast<std::size_t>(ch.side)];
        double c = t.c[static_cast<std::size_t>(ch.odour)];
        if (ch.taste_site == 1)  // Or42a: ethyl and propyl acetate
          c += t.c[kPropylAcetate];
        const double h = hill(c / ch.lo, 1.0);
        ch.a = relax(ch.a, h, dt, 2.0);
        return ch.r_spont + ch.r_max * std::max(-0.05, h - 0.6 * ch.a);
      }
      case Organ::hygro: {
        const double rh = std::clamp(in.humidity[static_cast<std::size_t>(ch.side)], 0.0, 1.0);
        const double x = ch.axis == 0 ? rh : 1.0 - rh;
        const double h = hill(x / 0.6, 4.0);
        ch.a = relax(ch.a, h, dt, 3.0);
        return ch.r_spont + ch.r_max * std::max(0.0, h + 0.5 * (h - ch.a));
      }
      case Organ::photoreceptor: {
        if (ch.ommatidium < 0)
          return 0.0;
        const double i = lum_[static_cast<std::size_t>(ch.side)]
                             [static_cast<std::size_t>(3 * ch.ommatidium + ch.receptor)];
        // Weber-adapting graded response: the semi-saturation tracks the recent intensity
        // (tau 0.3 s), with a partial plateau (Juusola & Hardie 2001); adapted to the first
        // image the eye sees
        ch.a = eye_prime_now_[static_cast<std::size_t>(ch.side)] ? i : relax(ch.a, i, dt, 0.3);
        const double sigma = std::pow(std::max(1e-4, ch.a), 0.85);
        return ch.r_max * (i / (i + sigma));
      }
    }
    return 0.0;
  }

  // Tonic-phasic campaniform response on a normalised strain x (Zill & Moran 1981).
  static double cs_rate(SenseChannel &ch, double x, double dt) {
    const double drive = above(x, ch.lo);
    ch.a = relax(ch.a, drive, dt, 0.1);
    return ch.r_max * std::max(0.0, 0.6 * drive + 0.8 * (drive - ch.a));
  }

  // How far a wing is out of its folded rest (rad, the largest of stroke, deviation and
  // pitch off the fold; the folded pose is each wing DOF's neutral angle).
  static double wing_out_of_fold(const FlySenseInput &in, int side) {
    static const std::array<std::array<int, 3>, 2> dofs = [] {
      std::array<std::array<int, 3>, 2> d{};
      for (int s = 0; s < 2; ++s) {
        const std::string p = s == 0 ? "lw_" : "rw_";
        d[static_cast<std::size_t>(s)] = {dof_index(p + "stroke"), dof_index(p + "deviation"),
                                          dof_index(p + "pitch")};
      }
      return d;
    }();
    if (!in.q)
      return 0.0;
    double x = 0.0;
    for (const int i : dofs[static_cast<std::size_t>(side)])
      if (i >= 0)
        x = std::max(x, std::abs(in.q[i] - kDofs[i].neutral_rad));
    return x;
  }

  static double lobe_open(const FlySenseInput &in, int lobe) {
    if (!in.q)
      return 0.0;
    const int i = dof_index(lobe == 0 ? "labellum_l_open" : "labellum_r_open");
    return i >= 0 ? in.q[i] : 0.0;
  }

  // A lobe that can feed the food canal: open, touching a wet (aqueous) surface.
  static bool drinking_lobe(const FlySenseInput &in, int lobe) {
    const auto *s = in.lobe_substance[static_cast<std::size_t>(lobe)];
    return in.lobe_contact[static_cast<std::size_t>(lobe)] && s && s->c[kWater] >= 0.5 &&
           lobe_open(in, lobe) > 0.3;
  }

  // Fluid drawn into the pharynx: a wet surface at an open labellum while the cibarial pump
  // runs (M3b refines the pump into a flow model).
  static double ingestion(const FlySenseInput &in) {
    const bool wet = drinking_lobe(in, 0) || drinking_lobe(in, 1);
    return wet ? std::clamp(in.pump, 0.0, 1.0) : 0.0;
  }

  // What the pharynx tastes: the fluid of the drinking lobes, the two mixed equally when
  // both drink; nothing from a lobe that is not drinking (dry cuticle, a closed lobe).
  static bool ingested(const FlySenseInput &in, SubstanceTable &out) {
    out = SubstanceTable{};
    int n = 0;
    for (int lobe = 0; lobe < 2; ++lobe)
      if (drinking_lobe(in, lobe)) {
        const auto &s = *in.lobe_substance[static_cast<std::size_t>(lobe)];
        for (std::size_t i = 0; i < out.c.size(); ++i)
          out.c[i] += s.c[i];
        ++n;
      }
    if (n == 0)
      return false;
    for (auto &c : out.c)
      c /= n;
    out.any = true;
    return true;
  }

  static double grn_drive(const SenseChannel &ch, const FlySenseInput &in) {
    const SubstanceTable *s = nullptr;
    SubstanceTable fluid;
    double gate = 1.0;
    switch (ch.taste_site) {
      case 0:
      case 1: {
        const auto leg = static_cast<std::size_t>(ch.leg);
        const int seg = ch.taste_site == 0 ? kTarsus1 : kTarsusDistal;
        if (!in.leg_contact[leg][static_cast<std::size_t>(seg)])
          return 0.0;
        s = in.leg_substance[leg][static_cast<std::size_t>(ch.taste_site)];
        break;
      }
      case 2:
      case 3: {
        const auto lobe = static_cast<std::size_t>(ch.side);
        if (!in.lobe_contact[lobe])
          return 0.0;
        s = in.lobe_substance[lobe];
        // taste pegs face the oral surface: only with the lobes spread
        if (ch.taste_site == 3 && lobe_open(in, ch.side) <= 0.3)
          return 0.0;
        break;
      }
      default:
        gate = ingestion(in);
        if (gate <= 0.0 || !ingested(in, fluid))
          return 0.0;
        s = &fluid;
    }
    return s ? gate * grn_activation(ch.grn, *s, ch.lo) : 0.0;
  }

  static bool contact(const SenseChannel &ch, const FlySenseInput &in) {
    const auto side = static_cast<std::size_t>(ch.side);
    if (ch.leg >= 0) {
      const auto &c = in.leg_contact[static_cast<std::size_t>(ch.leg)];
      switch (ch.site) {
        case ContactSite::leg_coxa:
          return c[kCoxa];
        case ContactSite::leg_femur:
          return c[kFemur];
        case ContactSite::leg_tibia:
          return c[kTibia];
        case ContactSite::leg_tarsus:
          return c[kTarsus1] || c[kTarsusDistal];
        case ContactSite::leg_tarsus_tip:
          return c[kTarsusDistal];
        case ContactSite::leg_ta1:
          return c[kTarsus1];
        default:
          return false;
      }
    }
    switch (ch.site) {
      case ContactSite::head:
        return in.head_contact[side];
      case ContactSite::eye:
        return in.eye_contact[side];
      case ContactSite::labellum:
        return in.lobe_contact[side];
      case ContactSite::haustellum:
        return in.haustellum_contact;
      case ContactSite::thorax:
        return in.thorax_contact[side];
      case ContactSite::abdomen:
        return in.abdomen_contact[side];
      case ContactSite::terminalia:
        return in.terminalia_contact;
      default:
        return false;
    }
  }

  // Johnston's organ (Kamikouchi et al. 2009 Nature 458:165; Yorozu et al. 2009 Nature
  // 458:201): static funiculus deflection from gravity on the arista and air relative to
  // the head (zones C/E opposite directions, F large), vibration from the own wingbeat
  // airflow (A high band, B and D low band), and near-field sound from another animal's
  // wings (sound_mm_s, sound_hz) weighted by the zone's frequency band (jo_band_gain).
  // Gravity counts from the upright rest posture (r17, set_upright_gravity): a level,
  // upright fly reads 0 and only a tilt, a wall or a ceiling deflects the arista [E from M:
  // C/E respond to static deflection, Kamikouchi 2009 PMID 19279630, Yorozu 2009]. Before
  // r17 the zero was gravity-free, so an upright fly sat at -0.73 deg, above zone E's 0.3 deg
  // threshold, and E fired tonically at rest. The C/E thresholds stay 0.3 / 1.5 deg [E,
  // supported by aPN3 responses to ~0.2 deg steps, Chang et al. 2016 Neuron 92:888,
  // PMID 27974164, doi:10.1016/j.neuron.2016.09.059]; gravity across the lever is about
  // 1 deg, so the ceiling and a wall head-down or side-on are above threshold; head-up on a
  // wall changes gravity almost across the push axis (-0.16 deg, a weak E response,
  // tests/jo_tests.cpp). Rejected alternative: Yorozu's "weak
  // below 0.04 mm" of arista displacement, 13 deg (7-15) over the 170 um lever [M: 165-175 um,
  // Azevedo & Wilson 2017], a calcium readout with an unknown contact point.
  // No spontaneous JO term: no source gives per-neuron spontaneous rates (documented gap).
  double jo_rate(SenseChannel &ch, const FlySenseInput &in, double dt) const {
    const auto &geo = antenna_[static_cast<std::size_t>(ch.side)];
    double air[3] = {in.air_head[0], in.air_head[1], in.air_head[2]};
    if (in.beating)  // induced flow of the own wings sweeps back over the head
      air[0] -= 0.8 * std::clamp(in.wing_power, 0.0, 1.0);
    double g = 0.0, a = 0.0;
    for (int i = 0; i < 3; ++i) {
      const auto k = static_cast<std::size_t>(i);
      g += (in.gravity_head[k] - gravity_upright_[k]) * geo.push[k];
      a += air[i] * geo.push[k];
    }
    // deflection (deg): about 1 deg for gravity across the lever, 4 deg per m/s of air
    const double theta = 1.0 * g + 4.0 * a;
    const double vib = in.beating ? std::clamp(in.wing_power, 0.0, 1.0) : 0.0;
    const auto side = static_cast<std::size_t>(ch.side);
    const auto heard_mm_s = [&](char zone) {
      double x = 0.0;
      for (std::size_t k = 0; k < static_cast<std::size_t>(kSoundCarriers); ++k)
        x += jo_band_gain(zone, in.sound_hz[side][k]) * std::max(0.0, in.sound_mm_s[side][k]);
      return x;
    };
    double x = 0.0;
    switch (ch.axis) {
      case 'a':
      case 'b': {
        const double v = (ch.axis == 'a' ? 1.0 : 0.3) * kJoOwnBeatMmS * vib + heard_mm_s(ch.axis);
        const std::size_t m = ch.k == 0 ? 0 : 1;
        const double drive = above(v, ch.lo, kJoAbHill[m]);
        ch.a = relax(ch.a, drive, dt, jo_adapt_tau_s_);
        return ch.r_max * std::max(0.0, drive - kJoAbAdaptFraction * ch.a);
      }
      case 'c':
        x = theta;
        break;
      case 'e':
        x = -theta;
        break;
      case 'd':
        x = 0.3 * vib + 0.2 * std::abs(theta) + kJoSoundPerMmS * heard_mm_s('d');
        break;
      default:
        x = std::abs(theta);
    }
    return ch.r_max * above(x, ch.lo);
  }

  // Graded photoreceptors: prime on each eye's first frame, then step on their own clock.
  void update_photoreceptors(double dt_s) {
    for (std::size_t c = 0; c < channels_.size(); ++c) {
      const int p = pr_index_[c];
      if (p < 0)
        continue;
      const auto &ch = channels_[c];
      if (eye_prime_now_[static_cast<std::size_t>(ch.side)])
        pr_[static_cast<std::size_t>(p)].prime(pr_intensity(ch));
    }
    pr_acc_s_ += dt_s;
    while (pr_acc_s_ >= kPrStepS) {
      pr_acc_s_ -= kPrStepS;
      for (std::size_t c = 0; c < channels_.size(); ++c)
        if (pr_index_[c] >= 0)
          pr_[static_cast<std::size_t>(pr_index_[c])].step(pr_intensity(channels_[c]),
                                                           pr_noise_on_ ? &pr_noise_ : nullptr);
    }
  }
  double pr_intensity(const SenseChannel &ch) const {
    return lum_[static_cast<std::size_t>(ch.side)]
               [static_cast<std::size_t>(3 * ch.ommatidium + ch.receptor)];
  }

  bool male_ = false;
  std::size_t relabelled_ = 0;
  PhotoreceptorIo pr_io_ = PhotoreceptorIo::spike;
  AfferentTrains trains_ = AfferentTrains::phase;
  std::uint64_t trains_seed_ = 0;
  bool pr_noise_on_ = true;
  PhotonNoise pr_noise_;
  std::vector<GradedPhotoreceptor> pr_;
  std::vector<int> pr_index_;  // per channel: index into pr_, -1 for a spiking channel
  double pr_acc_s_ = 0.0;
  // adaptation states start at their steady state: on the first update, and for the
  // photoreceptors on each eye's first frame (no start-up burst)
  bool primed_ = false;
  std::array<bool, 2> eye_primed_{}, eye_prime_now_{};
  std::vector<SenseChannel> channels_;
  std::vector<std::string> unknown_, absent_;
  std::array<std::vector<float>, 2> lum_;
  std::array<std::vector<char>, 2> eye_pale_;
  bool eye_custom_ = false;
  std::array<AntennaGeometry, 2> antenna_{antenna_geometry(0), antenna_geometry(1)};
  // head-frame gravity of the upright rest posture (set_upright_gravity); zero until set,
  // which is the pre-r17 gravity-free reference
  std::array<double, 3> gravity_upright_{};
  double jo_adapt_tau_s_ = jo_ab_adapt_tau_s();
};

}  // namespace nm_webots::fly
