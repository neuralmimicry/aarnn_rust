// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Two measured rhythm slots per chip: the two-slot primary for a Pi.Ka, and
//! the host record (`manager::BoardState`) knowing which oscillator each IO5
//! pin carries, so `pika serve` measures a slot on its own pin
//! (docs/an231/routing.md, "Two measured slots in pika serve").

use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::manager::BoardState;
use aarnn_an231::routing::{
    CabConfig, CabImage, CabLayout, Io5Output, Io5Pin, pin_routes, two_oscillator_chip,
    two_slot_primary,
};

fn data(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn raw(name: &str) -> Vec<u8> {
    ahf_bytes(&data(name)).unwrap()
}

fn chips(name: &str) -> Vec<ConfigImage> {
    ConfigStream::parse(&raw(name))
        .unwrap()
        .frames
        .iter()
        .map(|f| ConfigImage::from_frame(f).unwrap())
        .collect()
}

fn record(name: &str) -> BoardState {
    let raw = raw(name);
    BoardState::from_primary(&ConfigStream::parse(&raw).unwrap(), &raw).unwrap()
}

fn caps(image: &ConfigImage, cab: u8) -> [u8; 8] {
    CabConfig::identify(&CabImage::read(image, cab).unwrap())
        .unwrap()
        .caps()
}

#[test]
fn the_two_slot_primary_is_rebuilt_byte_for_byte() {
    let comp = chips("okika_4osc_comp.ahf");
    let osc = chips("okika_4osc.ahf");
    let sonar1 = chips("okika_sonar_fpaa1.ahf").remove(0);
    let sonar3 = chips("okika_sonar_fpaa3.ahf").remove(0);
    let pair = (caps(&osc[1], 1), caps(&osc[0], 1));
    let built = two_slot_primary(&comp, &sonar1, &sonar3, &[pair; 4]).unwrap();
    assert_eq!(built.to_bytes().unwrap(), raw("two_slot_primary.ahf"));
    let primary = chips("two_slot_primary.ahf");
    assert_eq!(primary.len(), 4);
    for (i, chip) in primary.iter().enumerate() {
        // Each chip is the 9 Dec hardware design (muxG for chip 0).
        let muxg = two_oscillator_chip(
            &comp[i],
            &sonar1,
            &sonar3,
            CabLayout::GainBilinearComparator,
            pair.0,
            pair.1,
        )
        .unwrap();
        assert_eq!(chip, &muxg.image().unwrap(), "chip {i}");
        // Banks 00-02 are Okika's 4osc_comp chip i except the IO5N selector
        // (bank 01 byte 13: comparator 4, measured on crowpi2 on 9 Dec), so
        // no IO cell is an input or a new output.
        let changed: Vec<(u8, u8)> = comp[i]
            .changes(chip)
            .into_iter()
            .filter(|c| c.0 <= 0x02)
            .map(|c| (c.0, c.1))
            .collect();
        assert_eq!(changed, vec![(0x01, 13)], "chip {i}");
        let io = Io5Output::decode(chip).unwrap();
        assert_eq!((io.p.code(), io.n.code()), (1, 4));
        // CAB4 is FPAASonar FPAA1's own CAB4 (its comparator reads CAB3
        // with FPAA1's value), CAB1 FPAA3's with the comparator on CAB2.
        assert_eq!(
            CabImage::read(chip, 4).unwrap(),
            CabImage::read(&sonar1, 4).unwrap()
        );
        assert_eq!(chip.get(0x04, 6), Some(0x01));
        let routes = pin_routes(chip);
        let got: Vec<(Io5Pin, u8, u8)> = routes
            .iter()
            .map(|r| (r.pin, r.path.oscillator_cab, r.path.comparator_cab))
            .collect();
        assert_eq!(got, vec![(Io5Pin::P, 2, 1), (Io5Pin::N, 3, 4)]);
    }
    // A mismatched chip list is refused.
    assert!(two_slot_primary(&comp, &sonar1, &sonar3, &[pair; 3]).is_err());
}

#[test]
fn the_record_says_which_oscillator_each_pin_carries() {
    // Okika 4osc: IO5 is the analogue output of CAB1's sine, no routes;
    // measurements of CAB1 read IO5P as they always did.
    let osc = record("okika_4osc.ahf");
    for chip in 0..4 {
        assert!(osc.routes(chip).is_empty());
        assert_eq!(osc.pin_for_oscillator(chip, 1), Some(Io5Pin::P));
        // IO5P shows CAB1's output only: 4osc's other oscillators have no
        // pin, so a slot there is refused rather than read on CAB1's line.
        assert_eq!(osc.pin_for_oscillator(chip, 2), None);
        assert_eq!(osc.pin_for_comparator(chip, 1).unwrap(), Some(Io5Pin::P));
    }
    // A record of 4osc serialises exactly as before routes existed.
    assert!(!serde_json::to_string(&osc).unwrap().contains("routes"));
    // Okika 4osc_comp: comparator 1 (CAB1) reads CAB4's oscillator on IO5P.
    let comp = record("okika_4osc_comp.ahf");
    assert_eq!(comp.pin_for_oscillator(0, 4), Some(Io5Pin::P));
    assert_eq!(comp.pin_for_oscillator(0, 1), None);
    assert_eq!(comp.oscillator_on_pin(0, Io5Pin::N), None);
    assert_eq!(comp.pin_for_comparator(0, 1).unwrap(), Some(Io5Pin::P));
    // The two-slot primary: eight measured slots.
    let mut two = record("two_slot_primary.ahf");
    let slots = two.measured_slots();
    assert_eq!(slots.len(), 8);
    for chip in 0..4 {
        assert_eq!(two.pin_for_oscillator(chip, 2), Some(Io5Pin::P));
        assert_eq!(two.pin_for_oscillator(chip, 3), Some(Io5Pin::N));
        assert_eq!(two.oscillator_on_pin(chip, Io5Pin::N), Some(3));
        assert_eq!(two.pin_for_comparator(chip, 4).unwrap(), Some(Io5Pin::N));
        assert_eq!(two.pin_for_comparator(chip, 2).unwrap(), None);
    }
    // A capacitor-only update (a rhythm) keeps the routes.
    let before = two.routes(1).to_vec();
    let mut target = two.image(1).unwrap();
    for (i, c) in [0xC0u8, 0xC0, 0x08, 0x60, 0xC0, 0xC0, 0x60, 0x08]
        .iter()
        .enumerate()
    {
        target.set(0x07, i as u8, *c).unwrap();
    }
    let plan = two.plan(1, &target).unwrap().unwrap();
    two.commit(&plan).unwrap();
    assert_eq!(two.routes(1), before.as_slice());
    // Moving IO5N off comparator 4 (bank 01 byte 13 to Clock0) drops the
    // IO5N slot; moving it back restores it.
    let mut target = two.image(1).unwrap();
    target.set(0x01, 13, 0xAA).unwrap();
    let plan = two.plan(1, &target).unwrap().unwrap();
    two.commit(&plan).unwrap();
    assert_eq!(two.pin_for_oscillator(1, 3), None);
    assert_eq!(two.pin_for_oscillator(1, 2), Some(Io5Pin::P));
    two.set_recorded(1, 0x01, 13, 0xA4).unwrap();
    assert_eq!(two.pin_for_oscillator(1, 3), Some(Io5Pin::N));
    // Records saved before routes existed gain them on load.
    let dir = std::env::temp_dir().join(format!("an231-two-slots-{}", std::process::id()));
    let path = dir.join("board.json");
    let mut old: serde_json::Value = serde_json::to_value(&two).unwrap();
    for chip in old["chips"].as_array_mut().unwrap() {
        chip.as_object_mut().unwrap().remove("routes");
    }
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&path, old.to_string()).unwrap();
    let loaded = BoardState::load(&path).unwrap();
    assert_eq!(loaded, two);
    std::fs::remove_dir_all(dir).unwrap();
}

// ---------------------------------------------------------------------------
// Hardware: the pin-aware `pika serve` on crowpi2 (9 Dec 2026, windows A, B
// and C), every reading in tests/data/sweeps/two_slot_serve_fpaa.csv and every
// safety check in two_slot_steps_fpaa.csv.
// ---------------------------------------------------------------------------

/// One reading or operation of a window.
#[derive(Debug, Clone)]
struct Row {
    window: String,
    step: String,
    chip: Option<usize>,
    pin: String,
    cab: Option<u8>,
    expected: Option<f64>,
    hz: Option<f64>,
    detail: String,
}

fn serve_rows(window: &str) -> Vec<Row> {
    data("sweeps/two_slot_serve_fpaa.csv")
        .lines()
        .skip(1)
        .map(|l| {
            let f: Vec<&str> = l.splitn(10, ',').collect();
            assert_eq!(f.len(), 10, "{l}");
            Row {
                window: f[1].into(),
                step: f[2].into(),
                chip: f[3].parse().ok(),
                pin: f[4].into(),
                cab: f[5].parse().ok(),
                expected: f[6].parse().ok(),
                hz: f[7].parse().ok(),
                detail: f[9].into(),
            }
        })
        .filter(|r| r.window == window)
        .collect()
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 {
        v[n / 2]
    } else {
        (v[n / 2 - 1] + v[n / 2]) / 2.0
    }
}

/// One chunked measurement of the eight IO5 lines: (chip, pin) -> Hz.
type Lines = std::collections::BTreeMap<(usize, String), f64>;

/// The all-lines readings of each step, in order.
fn all_lines(rows: &[Row]) -> Vec<(String, Lines)> {
    let mut out: Vec<(String, Lines)> = Vec::new();
    for r in rows.iter().filter(|r| r.detail == "all lines") {
        if out.last().is_none_or(|(s, _)| *s != r.step) {
            out.push((r.step.clone(), Default::default()));
        }
        out.last_mut()
            .unwrap()
            .1
            .insert((r.chip.unwrap(), r.pin.clone()), r.hz.unwrap());
    }
    out
}

#[test]
fn the_service_listed_eight_slots_and_measured_each_on_its_pin() {
    let rows = serve_rows("A");
    let slots = rows.iter().find(|r| r.step == "slots").unwrap();
    assert_eq!(
        slots.detail,
        "0P=CAB2;0N=CAB3;1P=CAB2;1N=CAB3;2P=CAB2;2N=CAB3;3P=CAB2;3N=CAB3"
    );
    let base = &all_lines(&rows)[0];
    assert_eq!(base.0, "base_all");
    assert_eq!(base.1.len(), 8);
    // The primary's codes: about 148.4 kHz on every IO5P, 80.1 kHz on every
    // IO5N (one chunked read of all eight lines).
    for ((_, pin), hz) in &base.1 {
        let want = if pin == "P" { 148.4e3 } else { 80.13e3 };
        assert!((hz / want - 1.0).abs() < 0.005, "{pin} {hz}");
    }
    // Asked by pin, the reply named that pin and the oscillator CAB the
    // record routes to it, and read that pin's oscillator (one read of
    // chip 1 IO5N came 3.9 % low: a chunk the scheduler interrupted).
    let by_pin: Vec<&Row> = rows
        .iter()
        .filter(|r| r.step.starts_with("base_pin"))
        .collect();
    assert_eq!(by_pin.len(), 8);
    for r in by_pin {
        let asked = &r.step["base_pin".len()..];
        assert_eq!(r.pin, asked);
        assert_eq!(r.cab, Some(if asked == "P" { 2 } else { 3 }));
        let own = base.1[&(r.chip.unwrap(), r.pin.clone())];
        assert!((r.hz.unwrap() / own - 1.0).abs() < 0.05, "{r:?}");
    }
    // Asked by CAB, the reply named the pin.
    let by_cab: Vec<(Option<u8>, &str)> = rows
        .iter()
        .filter(|r| r.step == "base_cab")
        .map(|r| (r.cab, r.pin.as_str()))
        .collect();
    assert_eq!(by_cab, vec![(Some(2), "P"), (Some(3), "N")]);
}

#[test]
fn retuning_one_slot_moved_only_its_own_pin() {
    let rows = serve_rows("A");
    let reads = all_lines(&rows);
    let base = reads[0].1.clone();
    let targets: std::collections::BTreeMap<String, f64> = rows
        .iter()
        .filter(|r| r.step.starts_with("rhythm_c") && r.step.ends_with('k'))
        .map(|r| {
            let t: f64 = r.detail.split_whitespace().nth(1).unwrap().parse().unwrap();
            (r.step["rhythm_".len()..].to_string(), t)
        })
        .collect();
    assert_eq!(targets.len(), 16, "four open-loop retunes per chip");
    let mut checked = 0;
    let (mut worst_self, mut worst_other) = (0.0f64, 0.0f64);
    let mut prev = (base.clone(), 1.0);
    for (step, cur) in reads.iter().skip(1) {
        let name = &step["after_".len()..];
        let (chip, pin) = if let Some(p) = name.strip_prefix("osc_c2") {
            (2usize, p.to_string())
        } else {
            (name[1..2].parse::<usize>().unwrap(), name[2..3].to_string())
        };
        let other = if pin == "P" { "N" } else { "P" }.to_string();
        // The sampler's common mode: a burst the scheduler interrupts reads
        // every line low together (up to 3.7 % here). The median of the six
        // lines on the other chips, against the first read, removes it.
        let scale = median(
            cur.iter()
                .filter(|((c, _), _)| *c != chip)
                .map(|(k, hz)| hz / base[k])
                .collect(),
        );
        let moved =
            cur[&(chip, other.clone())] / scale / (prev.0[&(chip, other.clone())] / prev.1) - 1.0;
        worst_other = worst_other.max(moved.abs());
        if let Some(t) = targets.get(name) {
            let own = cur[&(chip, pin.clone())];
            let before = prev.0[&(chip, pin.clone())];
            assert!((own / before - 1.0).abs() > 0.15, "{step}: a large move");
            worst_self = worst_self.max((own / scale / t - 1.0).abs());
            checked += 1;
        }
        prev = (cur.clone(), scale);
    }
    assert_eq!(checked, 16);
    // Every retune (19-25 % moves) landed within 1.2 % of its target, and
    // the chip's other pin stayed within 0.8 % of its last reading.
    assert!(worst_self < 0.012, "{worst_self}");
    assert!(worst_other < 0.008, "{worst_other}");
}

#[test]
fn closed_loop_tuning_measured_each_slot_on_its_own_pin() {
    let rows = serve_rows("A");
    for (step, target) in [("osc_c2N_60k", 60e3), ("osc_c2P_130k", 130e3)] {
        let last = rows.iter().rev().find(|r| r.step == step).unwrap();
        let err = last.hz.unwrap() / target - 1.0;
        assert!(err.abs() < 0.0015, "{step}: {err}");
    }
    let reads = all_lines(&rows);
    let after = |s: &str| reads.iter().find(|(n, _)| n == s).unwrap().1.clone();
    let (n, p) = (after("after_osc_c2N"), after("after_osc_c2P"));
    // IO5N kept its 60 kHz while IO5P was tuned to 130 kHz.
    assert!((n[&(2, "N".into())] / 60e3 - 1.0).abs() < 0.002);
    assert!((p[&(2, "N".into())] / n[&(2, "N".into())] - 1.0).abs() < 0.001);
    assert!((p[&(2, "P".into())] / 130e3 - 1.0).abs() < 0.001);
}

#[test]
fn both_slots_share_a_rhythm_clock_and_retune_apart() {
    let rows = serve_rows("A");
    let bands: Vec<&Row> = rows
        .iter()
        .filter(|r| r.step.starts_with("band_c0"))
        .collect();
    assert_eq!(bands.len(), 2);
    // One clock for the chip: the second band found it already set.
    assert!(
        bands[0]
            .detail
            .contains("clock 362.8 Hz codes (74;149) changed True")
    );
    assert!(bands[1].detail.contains("changed False"));
    let reads = |step: &str, pin: &str| -> Vec<f64> {
        rows.iter()
            .filter(|r| r.step == step && r.pin == pin)
            .map(|r| r.hz.unwrap())
            .collect()
    };
    // IO5P held 6 Hz (within 0.3 %) while IO5N moved from 8 to 10 Hz, and
    // IO5N held its rhythm while IO5P was retuned.
    for hz in reads("slow_c0_P6.0_readP", "P")
        .into_iter()
        .chain(reads("slow_c0_N10.0_readP", "P"))
    {
        assert!((hz / 6.0 - 1.0).abs() < 0.003, "{hz}");
    }
    let n8 = reads("slow_c0_N8.0_readN", "N");
    let n8_during_p = reads("slow_c0_P6.0_readN", "N");
    for hz in &n8_during_p {
        assert!((hz / median(n8.clone()) - 1.0).abs() < 0.006, "{hz}");
    }
    // The IO5N oscillator ran slow on the 362.8 Hz clock with the nominal
    // model (8 Hz read 7.22-7.26, 10 Hz read 9.25), while IO5P's 6 Hz was
    // within 0.3 %: the CAB3 oscillator's slow-clock deficit (window 2 of
    // the 9 Dec mux run saw the same, 2-18 % on 1 kHz and 250 Hz clocks).
    let n10 = reads("slow_c0_N10.0_readN", "N");
    assert!(n8.iter().all(|hz| (7.2..7.3).contains(hz)), "{n8:?}");
    assert!(n10.iter().all(|hz| (9.2..9.3).contains(hz)), "{n10:?}");
}

fn caps_of(detail: &str) -> [u8; 8] {
    let inner = detail.split('[').nth(1).unwrap().split(']').next().unwrap();
    let v: Vec<u8> = inner
        .split_whitespace()
        .map(|c| c.parse().unwrap())
        .collect();
    v.try_into().unwrap()
}

/// |error| of every held-out open-loop reading of IO5N labelled `label`.
fn held_out_errors(rows: &[Row], label: &str) -> Vec<f64> {
    rows.iter()
        .filter(|r| r.step.starts_with(&format!("{label}_N")) && r.step.ends_with("_read"))
        .map(|r| (r.hz.unwrap() / r.expected.unwrap() - 1.0).abs())
        .collect()
}

#[test]
fn the_io5n_oscillator_was_calibrated_through_its_own_pin() {
    use aarnn_an231::cam::{CapTable, SineOscillator};
    let rows = serve_rows("B");
    let cal = rows.iter().find(|r| r.step == "calibrate_c0N").unwrap();
    assert_eq!(
        (cal.chip, cal.pin.as_str(), cal.cab),
        (Some(0), "N", Some(3))
    );
    assert!(
        cal.detail.starts_with("points 755 failed 13 "),
        "{}",
        cal.detail
    );
    assert!(cal.detail.contains("clock 4000000.0 elapsed 133.5 s"));
    let table: CapTable =
        serde_json::from_str(&data("sweeps/two_slot_caps_fpaa0_cab3.json")).unwrap();
    assert_eq!((table.chip, table.cab, table.measured_points), (0, 3, 755));
    assert_eq!(table.clock_hz, 4.0e6);
    // The service chose the second set of codes with this table: each set's
    // prediction with it is the target the rhythm reported.
    for r in rows
        .iter()
        .filter(|r| r.step.starts_with("table_N") && !r.step.ends_with("_read"))
    {
        let osc = SineOscillator {
            caps: caps_of(&r.detail),
        };
        let predicted = osc.predict_hz_cal(4.0e6, Some(&table));
        assert!(
            (predicted / r.expected.unwrap() - 1.0).abs() < 1e-4,
            "{r:?}"
        );
    }
    // Five held-out targets (52-143 kHz) read twice each, before and after
    // the calibration: every reading within 2.6 % of its target, and no
    // measurable gain from the table (mean |error| 0.96 % nominal, 1.04 %
    // with it). At these frequencies the readings scatter by about 1 % (one
    // of each pair up to 1.3 % lower: an interrupted chunk), and the base
    // frequency drifted by up to 0.98 % during one byte's sweep.
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    let (nominal, with_table) = (
        held_out_errors(&rows, "nominal"),
        held_out_errors(&rows, "table"),
    );
    assert_eq!((nominal.len(), with_table.len()), (10, 10));
    assert!(nominal.iter().chain(&with_table).all(|e| *e < 0.026));
    assert!(
        (mean(&nominal) - 0.0096).abs() < 0.0005,
        "{}",
        mean(&nominal)
    );
    assert!(
        (mean(&with_table) - 0.0104).abs() < 0.0005,
        "{}",
        mean(&with_table)
    );
    assert!(cal.detail.contains("drift 0.00981"));
    // IO5P was not touched by IO5N's sweep: it read 147.0 kHz before and
    // 148.3 kHz after (its codes give 148.4 kHz).
    for step in ["nominal_P_unchanged", "table_P_unchanged"] {
        let r = rows.iter().find(|r| r.step == step).unwrap();
        assert_eq!(r.pin, "P");
        assert!((r.hz.unwrap() / 148.4e3 - 1.0).abs() < 0.01, "{r:?}");
    }
}

#[test]
fn the_io5n_oscillator_runs_slow_on_a_rhythm_clock_with_any_table() {
    let (a, b) = (serve_rows("A"), serve_rows("B"));
    // The same eight codes and the same 362.8 Hz clock: CAB2 (IO5P, window
    // B) read 7.991 Hz, CAB3 (IO5N, window A) 7.22-7.26 Hz.
    let a_n8 = a.iter().find(|r| r.step == "rhythm_c0N_8.0").unwrap();
    let b_p8 = b.iter().find(|r| r.step == "slow_rhythm_c0P_8.0").unwrap();
    assert_eq!(caps_of(&a_n8.detail), caps_of(&b_p8.detail));
    assert!(a_n8.detail.contains("f_cab 362.8") && b_p8.detail.contains("f_cab 362.8"));
    let read = |rows: &[Row], step: &str| -> Vec<f64> {
        rows.iter()
            .filter(|r| r.step == step)
            .map(|r| r.hz.unwrap())
            .collect()
    };
    let p8 = read(&b, "slow_c0P8.0_readP");
    assert!(p8.iter().all(|hz| (hz / 8.0 - 1.0).abs() < 0.002), "{p8:?}");
    let n8 = read(&a, "slow_c0_N8.0_readN");
    assert!(n8.iter().all(|hz| (hz / 8.0 - 1.0) < -0.09), "{n8:?}");
    // The 4 MHz table did not change that (it models capacitor mismatch,
    // which holds at any clock): with it, 8 Hz read 7.18-7.20 and 10 Hz
    // 9.45.
    let t8 = read(&b, "slow_c0N8.0_readN");
    let t10 = read(&b, "slow_c0N10.0_readN");
    assert!(t8.iter().all(|hz| (7.15..7.25).contains(hz)), "{t8:?}");
    assert!(t10.iter().all(|hz| (9.4..9.5).contains(hz)), "{t10:?}");
    // IO5N kept 10 Hz while IO5P was moved to 8 Hz.
    let during = read(&b, "slow_c0P8.0_readN");
    assert!((during[0] / t10[1] - 1.0).abs() < 0.001);
}

#[test]
fn closed_loop_tuning_reaches_the_io5n_slot_on_a_rhythm_clock_but_learns_no_gain() {
    use aarnn_an231::cam::{CapTable, PIKA_ACLK_HZ, SineOscillator, cab_clock_hz};
    use aarnn_an231::manager::OSC_CORRECTION_LIMIT_PPM;
    let rows = serve_rows("C");
    let band = rows.iter().find(|r| r.step == "band_c0N").unwrap();
    assert_eq!(
        (band.chip, band.pin.as_str(), band.cab),
        (Some(0), "N", Some(3))
    );
    assert!(
        band.detail
            .contains("clock 362.8 Hz codes (74;149) changed True")
    );
    let f_cab = cab_clock_hz(PIKA_ACLK_HZ, 74, 149);
    assert!((f_cab - 362.8).abs() < 0.05, "{f_cab}");
    // The experimental service still held window B's CAB3 table: every
    // rhythm's expected frequency is that table's prediction for its codes
    // (times a gain of 1).
    let table: CapTable =
        serde_json::from_str(&data("sweeps/two_slot_caps_fpaa0_cab3.json")).unwrap();
    let predict = |detail: &str| {
        SineOscillator {
            caps: caps_of(detail),
        }
        .predict_hz_cal(f_cab, Some(&table))
    };
    // `osc` to 8 Hz with a 1 % tolerance, measured on IO5N: pass 1 read
    // 7.46 Hz (-6.7 %); pass 2 aimed at 8.57 Hz and read 8.06 Hz (+0.77 %).
    let passes: Vec<&Row> = rows.iter().filter(|r| r.step == "slow_osc_c0N_8").collect();
    assert_eq!(passes.len(), 2);
    assert!(passes.iter().all(|p| p.pin == "N"));
    assert!((passes[0].hz.unwrap() / 8.0 - 1.0 + 0.0669).abs() < 0.001);
    assert!(passes[1].detail.starts_with("pass 2 aim 8.5737"));
    assert!((passes[1].hz.unwrap() / 8.0 - 1.0).abs() < 0.01);
    // Each pass read 6-7 % below the model's prediction for its own codes:
    // beyond the +-5 % the service accepts as a learned gain (it treats more
    // as a bad reading), so no correction was stored...
    for p in &passes {
        let ppm = (p.hz.unwrap() / predict(&p.detail) - 1.0) * 1e6;
        assert!(ppm < -f64::from(OSC_CORRECTION_LIMIT_PPM), "{ppm}");
        assert!(ppm > -70_000.0, "{ppm}");
    }
    // ...and the open-loop rhythms that followed used gain 1 and ran slow by
    // an amount that depends on the codes, not by one ratio: 10 Hz -5.0 %,
    // 6 Hz -12.1 %, 11 Hz -5.8 %.
    for (target, lo, hi) in [
        (10.0, -0.052, -0.048),
        (6.0, -0.123, -0.119),
        (11.0, -0.060, -0.056),
    ] {
        let set = rows
            .iter()
            .find(|r| r.step == format!("slow_rhythm_c0N_{target:.1}"))
            .unwrap();
        assert!(set.detail.contains("gain 1.00000"), "{}", set.detail);
        let expected = set.expected.unwrap();
        assert!((predict(&set.detail) / expected - 1.0).abs() < 1e-4);
        let read = rows
            .iter()
            .find(|r| r.step == format!("slow_c0N{target:.1}_readN"))
            .unwrap();
        assert_eq!((read.pin.as_str(), read.cab), ("N", Some(3)));
        let err = read.hz.unwrap() / target - 1.0;
        assert!((lo..hi).contains(&err), "{target} Hz: {err}");
    }
    // The same 10 Hz codes as window B, 23 minutes later: 9.4975 Hz against
    // 9.448-9.449 Hz, so the deficit repeats to within 0.6 %.
    let b = serve_rows("B");
    let b10 = b.iter().find(|r| r.step == "slow_rhythm_c0N_10.0").unwrap();
    let c10 = rows
        .iter()
        .find(|r| r.step == "slow_rhythm_c0N_10.0")
        .unwrap();
    assert_eq!(caps_of(&b10.detail), caps_of(&c10.detail));
    let c = rows
        .iter()
        .find(|r| r.step == "slow_c0N10.0_readN")
        .unwrap()
        .hz
        .unwrap();
    for r in b.iter().filter(|r| r.step == "slow_c0N10.0_readN") {
        assert!((c / r.hz.unwrap() - 1.0).abs() < 0.006, "{c} {r:?}");
    }
}

/// One logged board step: (utc, window, step, temp C, base C, throttled,
/// status pins ok).
fn steps() -> Vec<[String; 7]> {
    data("sweeps/two_slot_steps_fpaa.csv")
        .lines()
        .skip(1)
        .map(|l| {
            let f: Vec<String> = l.split(',').map(str::to_owned).collect();
            f.try_into().unwrap_or_else(|f| panic!("{f:?}"))
        })
        .collect()
}

#[test]
fn every_board_step_kept_the_status_pins_and_the_temperature_guard() {
    let steps = steps();
    let windows: std::collections::BTreeSet<&str> = steps.iter().map(|s| s[1].as_str()).collect();
    assert_eq!(windows, ["A", "B", "C"].into());
    for s in &steps {
        // No throttling at any step. The status pins were good after every
        // step; the watcher's row records `false` because it kills the serve
        // without reading them.
        assert_eq!(s[5], "0x0", "{s:?}");
        assert!(
            s[6] == "true" || (s[2] == "watcher_kill" && s[6] == "false"),
            "{s:?}"
        );
    }
    // The 4 C guard ended windows A (a reading after a step) and B (the
    // watcher, during one); window C stayed within 2 C of its baseline. After
    // the guard tripped only the two clock-restoring pokes ran.
    let over = |s: &[String; 7]| s[3].parse::<f64>().unwrap() - s[4].parse::<f64>().unwrap() > 4.0;
    for (window, trip) in [
        ("A", Some("slow_c0_N10.0_readP")),
        ("B", Some("watcher_kill")),
        ("C", None),
    ] {
        let rows: Vec<&[String; 7]> = steps.iter().filter(|s| s[1] == window).collect();
        let first = rows.iter().position(|s| over(s));
        assert_eq!(first.map(|i| rows[i][2].as_str()), trip, "{window}");
        if let Some(i) = first {
            assert!(
                rows[i + 1..].iter().all(|s| s[2].ends_with("(--clk)")),
                "{window}"
            );
        }
        let last_two: Vec<&str> = rows[rows.len() - 2..]
            .iter()
            .map(|s| s[2].as_str())
            .collect();
        assert_eq!(
            last_two,
            ["clock0 back to 2 (--clk)", "sys1 back to 0 (--clk)"],
            "{window}"
        );
    }
    let c_max = steps
        .iter()
        .filter(|s| s[1] == "C")
        .map(|s| s[3].parse::<f64>().unwrap() - s[4].parse::<f64>().unwrap())
        .fold(f64::MIN, f64::max);
    assert!(c_max <= 2.0, "{c_max}");
}
