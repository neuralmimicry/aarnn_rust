// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The comparator-input decode and the two measured outputs per chip
//! (crowpi2, 9 Dec 2026; docs/an231/routing.md, "Two measured outputs per
//! chip"), checked against the logged hardware data in `tests/data/sweeps`.

use aarnn_an231::cam::SineOscillator;
use aarnn_an231::config::{ConfigStream, ahf_bytes};
use aarnn_an231::image::ConfigImage;
use aarnn_an231::routing::{
    CabConfig, CabImage, CabLayout, GBC_COMPARATOR_INPUT_CODES, Io5Output, Io5Pin, SOURCE_CODES,
    Source, two_oscillator_chip,
};

fn data(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn chips(name: &str) -> Vec<ConfigImage> {
    let stream = ConfigStream::parse(&ahf_bytes(&data(name)).unwrap()).unwrap();
    stream
        .frames
        .iter()
        .map(|f| ConfigImage::from_frame(f).unwrap())
        .collect()
}

fn cab(image: &ConfigImage, n: u8) -> CabConfig {
    CabConfig::identify(&CabImage::read(image, n).unwrap()).expect("a known layout")
}

fn csv_rows(name: &str) -> Vec<Vec<String>> {
    data(&format!("sweeps/{name}"))
        .lines()
        .skip(1)
        .map(|l| l.split(',').map(String::from).collect())
        .collect()
}

fn median(mut v: Vec<f64>) -> f64 {
    assert!(!v.is_empty());
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

/// The source CAB an IO5P frequency names in a probe design, given the
/// oscillator frequency each CAB ran (None: no output).
fn source_of(hz: f64, oscillators: &[(u8, f64)]) -> Option<u8> {
    if hz == 0.0 {
        return None;
    }
    let (cab, f) = oscillators
        .iter()
        .min_by(|a, b| (a.1 - hz).abs().total_cmp(&(b.1 - hz).abs()))
        .unwrap();
    assert!((hz / f - 1.0).abs() < 0.08, "{hz} Hz is no oscillator");
    Some(*cab)
}

/// Probed value -> median IO5P frequency (all repeats).
fn scan(name: &str) -> Vec<(u8, f64)> {
    let rows = csv_rows("mux_scans_fpaa0.csv");
    let mut values: Vec<u8> = rows
        .iter()
        .filter(|r| r[0] == name && r[5] == "probe")
        .map(|r| u8::from_str_radix(&r[4], 16).unwrap())
        .collect();
    values.dedup();
    values
        .into_iter()
        .map(|v| {
            let hz = rows
                .iter()
                .filter(|r| {
                    r[0] == name && r[5] == "probe" && u8::from_str_radix(&r[4], 16).unwrap() == v
                })
                .map(|r| r[7].parse::<f64>().unwrap())
                .collect();
            (v, median(hz))
        })
        .collect()
}

// Oscillators of the probe designs (Okika `4osc` codes and one synthesised
// 40 kHz oscillator, all on the 4 MHz Clock0), as measured.
const MUX_A: [(u8, f64); 3] = [(1, 40_180.0), (2, 148_400.0), (3, 80_130.0)];
const MUX_B: [(u8, f64); 3] = [(2, 148_400.0), (3, 80_130.0), (4, 272_500.0)];

#[test]
fn comparator_inputs_are_identified_by_frequency() {
    // GainBilinearComparator bank B byte 6 in CAB4 (muxA) and CAB1 (muxB):
    // every code a source CAB answered to is in the table, and every code in
    // the table answered with its source.
    for (name, dest, oscillators) in [("A6", 4u8, &MUX_A[..]), ("B6", 1, &MUX_B[..])] {
        let seen = scan(name);
        assert_eq!(seen.len(), 7, "{name}: every other single-bit code");
        for (code, hz) in seen {
            let table = GBC_COMPARATOR_INPUT_CODES
                .iter()
                .find(|r| r.0 == dest && r.1 == code)
                .map(|r| r.2);
            assert_eq!(
                source_of(hz, oscillators).map(Source::Cab),
                table,
                "{name} {code:02X}"
            );
        }
    }
    // The original values (FPAASonar's) read the band pass's CAB, CAB3.
    for (dest, code) in [(4u8, 0x08u8), (1, 0x20)] {
        let r = GBC_COMPARATOR_INPUT_CODES
            .iter()
            .find(|r| r.0 == dest && r.1 == code)
            .unwrap();
        assert_eq!(r.2, Source::Cab(3));
        assert!(r.3.starts_with("sonar"));
    }
    // Bank B byte 29 does not move the comparator: CAB3 throughout.
    for name in ["A", "B"] {
        for (code, hz) in scan(name) {
            assert_eq!(source_of(hz, &MUX_A), Some(3), "{name} {code:02X}");
        }
    }
    // Okika's Comparator layout in CAB1 (muxD), bank A byte 17.
    let comparator = |code: u8| {
        SOURCE_CODES
            .iter()
            .find(|r| r.0 == CabLayout::Comparator && r.2 == 1 && r.3 == code & 0x0F)
            .map(|r| r.4)
    };
    for (code, hz) in scan("D") {
        let src = source_of(hz, &MUX_B).map(Source::Cab);
        match code {
            0x1A..=0x1F => assert_eq!(src, comparator(code), "D {code:02X}"),
            _ => assert_eq!(src, None, "D {code:02X} is static"),
        }
    }
}

#[test]
fn filter_input_is_bank_b_byte_29() {
    // muxF: Okika's comparator in CAB1 on CAB4's second op-amp (A17 = 1D,
    // threshold lowered to C1 = 20) reads the filter's output while CAB4's
    // byte 29 picks the filter's input: 18 = CAB2, 1C = CAB3, 1E nothing
    // (FPAA1's 1A = CAB1, which holds no signal here).
    let oscillators = [(2u8, 148_400.0), (3, 80_130.0)];
    let seen = scan("F1Dl_B29");
    let want = [(0x18u8, Some(2u8)), (0x1C, Some(3)), (0x1E, None)];
    assert_eq!(seen.len(), want.len());
    for ((code, hz), (wcode, wsrc)) in seen.into_iter().zip(want) {
        assert_eq!(code, wcode);
        assert_eq!(source_of(hz, &oscillators), wsrc, "{code:02X}");
        let table = SOURCE_CODES
            .iter()
            .find(|r| {
                r.0 == CabLayout::GainBilinearComparator
                    && r.1 == 1
                    && r.2 == 4
                    && r.3 == code & 0x0F
            })
            .map(|r| r.4);
        assert_eq!(table, wsrc.map(Source::Cab), "{code:02X}");
    }
    // At the default threshold (no `l`) the filter output never crossed it.
    for name in ["F1D_B29", "F1C_B29"] {
        assert!(scan(name).iter().all(|(_, hz)| *hz == 0.0), "{name}");
    }
}

#[test]
fn two_oscillators_are_measured_at_once_on_one_chip() {
    let comp = chips("okika_4osc_comp.ahf").remove(0);
    let osc = chips("okika_4osc.ahf");
    let sonar1 = chips("okika_sonar_fpaa1.ahf").remove(0);
    let sonar3 = chips("okika_sonar_fpaa3.ahf").remove(0);
    let (p, n) = (cab(&osc[1], 1).caps(), cab(&osc[0], 1).caps());
    for first in [CabLayout::GainBilinearComparator, CabLayout::Comparator] {
        let chip = two_oscillator_chip(&comp, &sonar1, &sonar3, first, p, n).unwrap();
        assert!(chip.notes().is_empty(), "{:?}", chip.notes());
        let routed = chip.routed_paths();
        assert_eq!(routed.len(), 2);
        assert_eq!((routed[0].0, routed[0].1.oscillator_cab), (Io5Pin::P, 2));
        assert_eq!((routed[1].0, routed[1].1.oscillator_cab), (Io5Pin::N, 3));
        assert_eq!(routed[0].1.comparator_cab, 1);
        assert_eq!(routed[1].1.comparator_cab, 4);
        let io = Io5Output::decode(&chip.image().unwrap()).unwrap();
        assert_eq!((io.p.code(), io.n.code()), (1, 4));
    }
    // On crowpi2 (both designs): IO5P follows CAB2 and IO5N CAB3; a
    // capacitor-only retune of one oscillator moves its own pin only.
    let rows = csv_rows("mux_two_slots_fpaa0.csv");
    for design in ["muxG", "muxK"] {
        let pins = |step: &str| {
            let r: Vec<&Vec<String>> = rows
                .iter()
                .filter(|r| r[0] == design && r[1] == step)
                .collect();
            assert!(r.len() >= 2, "{design} {step}");
            let f = |i: usize| median(r.iter().map(|x| x[i].parse().unwrap()).collect());
            (f(3), f(5))
        };
        let (p0, n0) = pins("base");
        assert!((p0 / 148_400.0 - 1.0).abs() < 0.005, "{design} IO5P {p0}");
        assert!((n0 / 80_130.0 - 1.0).abs() < 0.005, "{design} IO5N {n0}");
        for (step, target) in [
            ("cab2_120k", 120e3),
            ("cab2_180k", 180e3),
            ("cab3_60k", 60e3),
            ("cab3_100k", 100e3),
        ] {
            let (p, n) = pins(step);
            let (moved, still, base) = if step.starts_with("cab2") {
                (p, n, n0)
            } else {
                (n, p, p0)
            };
            // the oscillator model's open-loop accuracy (cam.rs: within
            // 1.6 % of Okika's designs; nominal codes here)
            let caps = SineOscillator::synthesize(target, 4e6).unwrap();
            let predicted = caps.predict_hz(4e6);
            assert!(
                (moved / predicted - 1.0).abs() < 0.025,
                "{design} {step}: {moved} vs {predicted}"
            );
            assert!(
                (still / base - 1.0).abs() < 0.002,
                "{design} {step}: the other pin moved ({still} vs {base})"
            );
        }
        let (pb, nb) = pins("back");
        assert!((pb / p0 - 1.0).abs() < 0.002 && (nb / n0 - 1.0).abs() < 0.002);
    }
}

#[test]
fn the_board_windows_stayed_inside_the_safety_limits() {
    // Every logged step of the 9 Dec windows (programs, one-byte pokes and
    // capacitor-only updates of chip 0) kept CFGFLG_B, ACTIVATE and ERR_B
    // high with no throttling. Windows 1 and 3 stopped at the first reading
    // more than 4 C over their baseline (the guard). After that only the
    // clock was set back, and that was in window 3.
    let rows = csv_rows("mux_steps_fpaa0.csv");
    assert!(rows.len() > 240);
    for (i, r) in rows.iter().enumerate() {
        assert_eq!(r[5], "0x0", "throttled at {}", r[0]);
        assert_eq!(r[6], "true", "pins at {}", r[0]);
        let rise: f64 = r[3].parse::<f64>().unwrap() - r[4].parse::<f64>().unwrap();
        let last_of_window = rows.get(i + 1).is_none_or(|n| n[1] != r[1]);
        assert!(rise <= 4.0 || last_of_window, "temperature at {}", r[0]);
    }
    // Only chip 0's comparator, filter and capacitor bytes and the Clock0 /
    // SYS1 clock bytes (WRITE_DATA_CLK) were poked.
    for r in rows.iter().filter(|r| r[2].starts_with("poke")) {
        let w: Vec<&str> = r[2].split_whitespace().collect();
        let (bank, byte): (u8, u8) = (w[2].parse().unwrap(), w[4].parse().unwrap());
        match bank {
            0 => {
                assert!(matches!(byte, 7 | 9), "{}", r[2]);
                assert!(r[2].contains("--clk"), "{}", r[2]);
            }
            3 | 5 | 7 | 9 => assert!(byte < 8 || byte == 17, "{}", r[2]),
            4 | 10 => assert!(matches!(byte, 6 | 29), "{}", r[2]),
            _ => panic!("{}", r[2]),
        }
    }
}

#[test]
fn two_oscillators_also_run_on_rhythm_clocks() {
    // muxG with chip 0 prescaled (SYS1 250; Clock0 16 = 1 kHz, then 64 =
    // 250 Hz CAB clock), both pins read by one sleep-based spaced burst;
    // one-byte retunes of a coupling capacitor (f ~ sqrt(C3)).
    let rows = csv_rows("prescaled_spaced_fpaa0.csv");
    let hz = |label: &str, col: usize| {
        median(
            rows.iter()
                .filter(|r| r[1].starts_with(label))
                .map(|r| r[col].parse().unwrap())
                .collect(),
        )
    };
    let (p, n) = (4, 8);
    // 4 MHz frequencies of the two oscillators (window 1, mux_two_slots).
    let (p4m, n4m) = (148_380.0, 80_130.0);
    // 1 kHz: CAB2 on IO5P within 1.5 % of its 4 MHz ratio; CAB3 2.1 % slow.
    let (p0, n0) = (hz("muxGs1k_base", p), hz("muxGs1k_base", n));
    assert!((p0 / (p4m / 4000.0) - 1.0).abs() < 0.015, "{p0}");
    assert!((n0 / (n4m / 4000.0) - 1.0).abs() < 0.025, "{n0}");
    // CAB3 3C -> 50: IO5N x sqrt(80/60) from the healed frequency, IO5P
    // unmoved.
    let up = (80.0f64 / 60.0).sqrt();
    let n_back = hz("muxGs1k_cab3_back", n);
    assert!((hz("muxGs1k_cab3c3_50", n) / (n_back * up) - 1.0).abs() < 0.005);
    assert!((hz("muxGs1k_cab3c3_50", p) / p0 - 1.0).abs() < 0.003);
    // CAB2 78 -> 5A: IO5P x sqrt(90/120), IO5N unmoved.
    let down = (90.0f64 / 120.0).sqrt();
    assert!((hz("muxGs1k_cab2c3_5A", p) / (p0 * down) - 1.0).abs() < 0.005);
    assert!((hz("muxGs1k_cab2c3_5A", n) / n0 - 1.0).abs() < 0.005);
    // 250 Hz: CAB2 still within 1.5 %; Okika's 80 kHz codes in CAB3 run
    // 18 % slow until the coupling capacitor is raised, then on the model.
    let (p250, n250) = (hz("muxGs250_base", p), hz("muxGs250_base", n));
    assert!((p250 / (p4m / 16_000.0) - 1.0).abs() < 0.015, "{p250}");
    let slow = n250 / (n4m / 16_000.0);
    assert!((0.80..0.85).contains(&slow), "{slow}");
    let raised = hz("muxGs250_cab3c3_50", n) / (n4m / 16_000.0 * up);
    assert!((raised - 1.0).abs() < 0.01, "{raised}");
    assert!((hz("muxGs250_cab3c3_50", p) / p250 - 1.0).abs() < 0.003);
    assert!((hz("muxGs250_cab3_back", n) / n250 - 1.0).abs() < 0.005);
}
