// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `pika`: inspect AN231E04 configuration files and drive an Okika Pi.Ka.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use aarnn_an231::config::{ConfigStream, Header, ahf_bytes};
use aarnn_an231::image::{ConfigImage, encoded_len};
use aarnn_an231::manager::BoardState;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(about = "AN231E04 configuration tools and Okika Pi.Ka control")]
struct Cli {
    /// Host record of what each chip holds (there is no readback).
    #[arg(long, global = true)]
    state: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Summarise a .ahf file as JSON.
    Parse { file: PathBuf },
    /// Print every block of a .ahf file.
    Dump { file: PathBuf },
    /// Byte changes and minimal blocks from chip A of file A to chip B of file B.
    Diff {
        a: PathBuf,
        b: PathBuf,
        #[arg(long, default_value_t = 0)]
        chip_a: usize,
        #[arg(long, default_value_t = 0)]
        chip_b: usize,
    },
    /// Plan the update frame that moves a chip (per the state file) to chip
    /// `target_chip` of `target`, without touching hardware.
    Plan {
        #[arg(long)]
        chip: usize,
        target: PathBuf,
        #[arg(long, default_value_t = 0)]
        target_chip: usize,
    },
    /// The measured slots (which oscillator CAB each chip's IO5P and IO5N
    /// carry) of a design file, or of the state file's record when no file
    /// is given. No hardware.
    Slots { file: Option<PathBuf> },
    /// Read CFGFLG_B / ACTIVATE / ERR_B / RESET_B.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Status,
    /// Primary-configure all FPAAs from a .ahf file and record the state.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Program {
        file: PathBuf,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Send the minimal update moving `chip` to chip `target_chip` of
    /// `target` (a whole design: bytes the current design set and the target
    /// leaves out are cleared to their reset value), check ERR_B/ACTIVATE,
    /// and record it. Updates that touch the IO and routing banks (01, 02)
    /// are refused unless --allow-routing: a design that drives a pad the
    /// board also drives can damage hardware.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Update {
        #[arg(long)]
        chip: usize,
        target: PathBuf,
        #[arg(long, default_value_t = 0)]
        target_chip: usize,
        #[arg(long)]
        allow_routing: bool,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Estimate the frequency on each IO5 line.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Measure {
        #[arg(long, default_value_t = 40)]
        chunks: usize,
        #[arg(long, default_value_t = 20_000)]
        chunk_len: usize,
        #[arg(long, default_value_t = 3)]
        debounce: usize,
        /// Evenly spaced burst instead, one read every N microseconds (slow signals).
        #[arg(long)]
        interval_us: Option<f64>,
        /// Words in a spaced burst.
        #[arg(long, default_value_t = 12_000)]
        stored: usize,
        /// A spaced burst sized for a signal near this frequency: 400 reads
        /// per period over `--periods` periods (overrides --interval-us and
        /// --stored). Prints the duty over whole periods too.
        #[arg(long)]
        expected_hz: Option<f64>,
        #[arg(long, default_value_t = 30)]
        periods: usize,
        /// With a spaced burst: write every IO5 line's samples to this file
        /// (first line: elapsed seconds and sample count; then one line per
        /// pin, `pin:` followed by a 0/1 per sample) to look at a pattern.
        #[arg(long)]
        trace: Option<PathBuf>,
        /// With a spaced burst: spin through every wait instead of sleeping
        /// through the long ones (the sampler before 7 Dec 2026), to check
        /// the sleeping sampler against. Holds a core for the whole burst.
        #[arg(long)]
        spin: bool,
    },
    /// Retune the sine oscillator in CAB `cab` of `chip` to `freq` Hz with
    /// live updates, measuring and correcting (closed loop). The CAB must
    /// hold a sine oscillator; the CAB clock is read from the board state.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Osc {
        #[arg(long)]
        chip: usize,
        #[arg(long)]
        freq: f64,
        #[arg(long, default_value_t = 1)]
        cab: u8,
        /// Also choose Clock0 (bank 00 byte 7) for the target. Clock0 may be
        /// shared by other CAMs on the chip, so this must be explicit.
        #[arg(long)]
        allow_clock: bool,
        /// Measure-and-correct passes (1 = open loop).
        #[arg(long, default_value_t = 3)]
        passes: usize,
        /// Stop correcting once within this fraction of the target.
        #[arg(long, default_value_t = 0.001)]
        tolerance: f64,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Re-program the recorded primary stream and replay the live changes
    /// recorded since (for a board that lost its configuration).
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Heal {
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Own the board and serve JSON requests (one line per connection);
    /// heal automatically when the chips lose their configuration.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Serve {
        #[arg(long, default_value = "127.0.0.1:7979")]
        listen: String,
        /// Primary-configure this file at start when there is no state yet.
        #[arg(long)]
        initial_ahf: Option<PathBuf>,
        #[arg(long, default_value_t = 2_000)]
        check_ms: u64,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Set the pulse width of a comparator slicing a sine (CAB bank A bytes
    /// 0-1, as in Okika's 4osc_comp), closed loop on the measured duty.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Duty {
        #[arg(long)]
        chip: usize,
        #[arg(long)]
        duty: f64,
        #[arg(long, default_value_t = 1)]
        cab: u8,
        #[arg(long, default_value_t = 3)]
        passes: usize,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Write one byte of one chip with a live update. CAB banks (03-0A) are
    /// allowed; bank 00 (clocks/power) needs --experimental; IO and routing
    /// banks (01, 02) are refused (output contention can damage hardware).
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Poke {
        #[arg(long)]
        chip: usize,
        #[arg(long)]
        bank: u8,
        #[arg(long)]
        byte: u8,
        #[arg(long, value_parser = parse_byte)]
        value: u8,
        /// Use WRITE_DATA_CLK so new clock dividers take effect.
        #[arg(long)]
        clk: bool,
        #[arg(long)]
        experimental: bool,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Measure how long a live update takes to change chip `chip`'s
    /// oscillator: alternate between the oscillator of chip `a_chip` and
    /// `b_chip` of `file`, sample in short timed slices after each update,
    /// and report when the frequency settles. Restores the original codes.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Latency {
        #[arg(long)]
        chip: usize,
        file: PathBuf,
        #[arg(long, default_value_t = 0)]
        a_chip: usize,
        #[arg(long, default_value_t = 1)]
        b_chip: usize,
        #[arg(long, default_value_t = 6)]
        repeats: usize,
        /// Print every slice's frequency for the first transition.
        #[arg(long)]
        trace: bool,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Step one CAB byte of one chip through a range with live updates,
    /// measure that chip's IO5P (or `--pin n`) after each step, then restore
    /// it. Only CAB banks (03-0A) and codes 1-255 are allowed.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Sweep {
        #[arg(long)]
        chip: usize,
        #[arg(long)]
        bank: u8,
        #[arg(long)]
        byte: u8,
        #[arg(long, default_value_t = 1)]
        from: u8,
        #[arg(long, default_value_t = 255)]
        to: u8,
        #[arg(long, default_value_t = 8)]
        step: u8,
        #[arg(long, default_value_t = 20)]
        settle_ms: u64,
        /// The IO5 pin to measure (p or n).
        #[arg(long, default_value = "p")]
        pin: aarnn_an231::routing::Io5Pin,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
}

#[cfg(all(feature = "pika", target_os = "linux"))]
fn parse_byte(s: &str) -> Result<u8, String> {
    let s = s.trim();
    let parsed = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u8::from_str_radix(hex, 16),
        None => s.parse::<u8>(),
    };
    parsed.map_err(|e| format!("{s}: {e}"))
}

fn load(file: &Path) -> Result<(ConfigStream, Vec<u8>), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let raw = ahf_bytes(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    let stream = ConfigStream::parse(&raw).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok((stream, raw))
}

fn chip_image(stream: &ConfigStream, chip: usize) -> Result<ConfigImage, String> {
    let frame = stream
        .frames
        .get(chip)
        .ok_or(format!("chip {chip} not in file"))?;
    ConfigImage::from_frame(frame).map_err(|e| e.to_string())
}

/// Own the board first, then read its record, so no other process can
/// change the board between the read and the update.
#[cfg(all(feature = "pika", target_os = "linux"))]
fn open_with_state(
    spi_hz: u32,
    state_file: &Path,
) -> Result<(aarnn_an231::pika::PikaBoard, BoardState), String> {
    let board = aarnn_an231::pika::PikaBoard::open(spi_hz).map_err(|e| e.to_string())?;
    let state =
        BoardState::load(state_file).map_err(|e| format!("{}: {e}", state_file.display()))?;
    Ok((board, state))
}

/// `control::apply`, then persist the record whatever happened (a failed
/// update marks it `needs_heal`).
#[cfg(all(feature = "pika", target_os = "linux"))]
fn apply_and_save(
    board: &aarnn_an231::pika::PikaBoard,
    state: &mut BoardState,
    plan: &aarnn_an231::manager::UpdatePlan,
    state_file: &Path,
) -> Result<aarnn_an231::pika::Status, String> {
    let result = aarnn_an231::control::apply(board, state, plan);
    state.save(state_file).map_err(|e| e.to_string())?;
    result.map_err(|e| {
        if state.needs_heal {
            format!("{e}; the chips may differ from the record: run `pika heal`")
        } else {
            e.to_string()
        }
    })
}

/// IO and routing banks a change would write.
fn routing_banks(target: &ConfigImage, current: &ConfigImage) -> Vec<u8> {
    target
        .banks_changed_from(current)
        .into_iter()
        .filter(|b| matches!(b, 0x01 | 0x02))
        .collect()
}

fn state_path(cli_state: &Option<PathBuf>) -> PathBuf {
    cli_state.clone().unwrap_or_else(|| {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        home.join(".local/state/aarnn-an231/board.json")
    })
}

fn hex(data: &[u8]) -> String {
    data.iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ")
}

fn json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|e| e.to_string())
}

fn run(cli: Cli) -> Result<(), String> {
    let state_file = state_path(&cli.state);
    match cli.command {
        Command::Parse { file } => {
            let (stream, raw) = load(&file)?;
            let chips = stream
                .frames
                .iter()
                .map(|f| {
                    let image = ConfigImage::from_frame(f).map_err(|e| e.to_string())?;
                    Ok(serde_json::json!({
                        "header": f.header,
                        "control": format!("{:02X}", f.control.0),
                        "blocks": f.blocks.len(),
                        "data_bytes": f.data_bytes(),
                        "banks": image.bank_usage().iter().map(|(b, n)| format!("{b:02X}:{n}")).collect::<Vec<_>>(),
                    }))
                })
                .collect::<Result<Vec<_>, String>>()?;
            println!(
                "{}",
                json(&serde_json::json!({
                    "file": file,
                    "bytes": raw.len(),
                    "leading_nulls": stream.leading_nulls,
                    "frame_end_nulls": stream.frame_end_nulls,
                    "trailing_nulls": stream.trailing_nulls,
                    "chips": chips,
                }))?
            );
        }
        Command::Dump { file } => {
            let (stream, _) = load(&file)?;
            for (i, frame) in stream.frames.iter().enumerate() {
                let head = match frame.header {
                    Header::Primary { device_id, addr1 } => {
                        format!("primary addr1={addr1} id={}", hex(&device_id))
                    }
                    Header::Update { addr } => format!("update addr={addr:02X}"),
                };
                println!("chip {i}: {head} control={:02X}", frame.control.0);
                for b in &frame.blocks {
                    println!(
                        "  bank {:02X} byte {:2} [{:3}] {}",
                        b.bank,
                        b.byte,
                        b.data.len(),
                        hex(&b.data)
                    );
                }
            }
        }
        Command::Diff {
            a,
            b,
            chip_a,
            chip_b,
        } => {
            let ia = chip_image(&load(&a)?.0, chip_a)?;
            let ib = chip_image(&load(&b)?.0, chip_b)?;
            for (bank, byte, old, new) in ia.changes(&ib) {
                println!("bank {bank:02X} byte {byte:2}: {old:02X?} -> {new:02X?}");
            }
            let blocks = ia.diff(&ib);
            println!(
                "minimal update: {} blocks, {} block bytes (whole chip: {} bytes)",
                blocks.len(),
                encoded_len(&blocks),
                encoded_len(&ib.to_blocks())
            );
            for b in &blocks {
                println!(
                    "  bank {:02X} byte {:2} [{:3}] {}",
                    b.bank,
                    b.byte,
                    b.data.len(),
                    hex(&b.data)
                );
            }
        }
        Command::Plan {
            chip,
            target,
            target_chip,
        } => {
            let state = BoardState::load(&state_file)
                .map_err(|e| format!("{}: {e}", state_file.display()))?;
            let current = state.image(chip).map_err(|e| e.to_string())?;
            let image = chip_image(&load(&target)?.0, target_chip)?.replacing(&current);
            let routing = routing_banks(&image, &current);
            if !routing.is_empty() {
                println!("note: this update writes IO/routing banks {routing:02X?}");
            }
            match state.plan(chip, &image).map_err(|e| e.to_string())? {
                None => println!("chip {chip} already holds that configuration"),
                Some(plan) => println!(
                    "chip {chip}: {} changed bytes, update stream {} bytes (primary reconfiguration of the board: {} bytes)\n{}",
                    plan.changed_bytes,
                    plan.stream.len(),
                    state.primary_bytes(),
                    hex(&plan.stream)
                ),
            }
        }
        Command::Slots { file } => {
            let state = match &file {
                Some(f) => {
                    let (stream, raw) = load(f)?;
                    BoardState::from_primary(&stream, &raw).map_err(|e| e.to_string())?
                }
                None => BoardState::load(&state_file)
                    .map_err(|e| format!("{}: {e}", state_file.display()))?,
            };
            for chip in 0..state.chips.len() {
                let routes = state.routes(chip);
                if routes.is_empty() {
                    println!("chip {chip}: no comparator routes (IO5P reads CAB1, as before)");
                }
                for r in routes {
                    println!(
                        "chip {chip}: {} = oscillator CAB{} through comparator {}{}",
                        r.pin,
                        r.path.oscillator_cab,
                        r.path.comparator_cab,
                        r.path
                            .relay_cab
                            .map(|c| format!(" (band pass in CAB{c})"))
                            .unwrap_or_default()
                    );
                }
            }
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Status => {
            let board = aarnn_an231::pika::PikaBoard::open(1_000_000).map_err(|e| e.to_string())?;
            println!("{}", json(&board.status())?);
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Program { file, spi_hz } => {
            let (stream, raw) = load(&file)?;
            let bytes = stream.to_bytes().map_err(|e| e.to_string())?;
            let board = aarnn_an231::pika::PikaBoard::open(spi_hz).map_err(|e| e.to_string())?;
            let report = board
                .program_primary(&bytes, aarnn_an231::pika::ClockSource::Local16MHz)
                .map_err(|e| e.to_string())?;
            let state = BoardState::from_primary(&stream, &raw).map_err(|e| e.to_string())?;
            state.save(&state_file).map_err(|e| e.to_string())?;
            println!("{}", json(&report)?);
            println!("state: {}", state_file.display());
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Update {
            chip,
            target,
            target_chip,
            allow_routing,
            spi_hz,
        } => {
            let (board, mut state) = open_with_state(spi_hz, &state_file)?;
            let current = state.image(chip).map_err(|e| e.to_string())?;
            let image = chip_image(&load(&target)?.0, target_chip)?.replacing(&current);
            let routing = routing_banks(&image, &current);
            if !routing.is_empty() && !allow_routing {
                return Err(format!(
                    "refusing: the update writes IO/routing banks {routing:02X?}; check the pads it drives, then pass --allow-routing"
                ));
            }
            let Some(plan) = state.plan(chip, &image).map_err(|e| e.to_string())? else {
                println!("chip {chip} already holds that configuration");
                return Ok(());
            };
            let start = std::time::Instant::now();
            let status = apply_and_save(&board, &mut state, &plan, &state_file)?;
            let elapsed_us = start.elapsed().as_micros();
            println!(
                "chip {chip}: {} bytes changed with a {}-byte update in {elapsed_us} us; status {status:?}",
                plan.changed_bytes,
                plan.stream.len()
            );
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Measure {
            chunks,
            chunk_len,
            debounce,
            interval_us,
            stored,
            expected_hz,
            periods,
            trace,
            spin,
        } => {
            use aarnn_an231::pika::pins;
            let (interval_us, stored) = match expected_hz {
                Some(f) if f.is_finite() && f > 0.0 && (1..=5_000).contains(&periods) => {
                    (Some(1e6 / (f * 400.0)), periods * 400)
                }
                Some(f) => {
                    return Err(format!(
                        "--expected-hz must be positive with --periods 1..=5000, got {f} and {periods}"
                    ));
                }
                None => (interval_us, stored),
            };
            if let Some(us) = interval_us
                && !(us.is_finite() && us > 0.0 && us <= 1e6)
            {
                return Err(format!("--interval-us must be in (0, 1e6], got {us}"));
            }
            if chunks == 0 || chunk_len == 0 || stored == 0 {
                return Err("--chunks, --chunk-len and --stored must be at least 1".into());
            }
            let board = aarnn_an231::pika::PikaBoard::open(1_000_000).map_err(|e| e.to_string())?;
            if let Some(us) = interval_us {
                let interval = std::time::Duration::from_secs_f64(us * 1e-6);
                let (words, elapsed) = if spin {
                    board.gpio.sample_spaced_busy(stored, interval)
                } else {
                    board.gpio.sample_spaced(stored, interval)
                };
                let pin_list: Vec<u8> = pins::IO5.iter().flat_map(|(p, n)| [*p, *n]).collect();
                let est = aarnn_an231::measure::estimate(
                    &words,
                    elapsed.as_secs_f64(),
                    &pin_list,
                    debounce,
                );
                println!(
                    "{stored} words {us} us apart in {:.3} ms ({})",
                    elapsed.as_secs_f64() * 1e3,
                    if spin { "spinning" } else { "sleeping" }
                );
                if let Some(path) = &trace {
                    let mut text = format!("{} {}\n", elapsed.as_secs_f64(), words.len());
                    for pin in &pin_list {
                        text.push_str(&format!("{pin}:"));
                        text.extend(
                            words
                                .iter()
                                .map(|w| if w & (1 << pin) != 0 { '1' } else { '0' }),
                        );
                        text.push('\n');
                    }
                    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
                }
                for e in est {
                    let duty = aarnn_an231::measure::whole_period_duty(&words, e.pin, debounce)
                        .map(|(d, n)| format!("duty {d:.4} over {n} periods"))
                        .unwrap_or_else(|| "duty -".into());
                    println!(
                        "pin {:2}: {:9.3} Hz, {} rising, high {:.4}, {duty}",
                        e.pin, e.freq_hz, e.rising_edges, e.high_fraction
                    );
                }
                return Ok(());
            }
            let est = board.measure_io5(chunks, chunk_len, debounce);
            for (i, (p, n)) in pins::IO5.iter().enumerate() {
                let ep = est.iter().find(|e| e.pin == *p).ok_or("pin")?;
                let en = est.iter().find(|e| e.pin == *n).ok_or("pin")?;
                println!(
                    "FPAA{i}: IO5P {:9.1} Hz (high {:.4})  IO5N {:9.1} Hz (high {:.4})",
                    ep.freq_hz, ep.high_fraction, en.freq_hz, en.high_fraction
                );
            }
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Osc {
            chip,
            freq,
            cab,
            allow_clock,
            passes,
            tolerance,
            spi_hz,
        } => {
            let (board, mut state) = open_with_state(spi_hz, &state_file)?;
            let result = aarnn_an231::control::tune_oscillator(
                &board,
                &mut state,
                chip,
                freq,
                cab,
                allow_clock,
                passes,
                tolerance,
                None,
            );
            state.save(&state_file).map_err(|e| e.to_string())?;
            for p in result.map_err(|e| e.to_string())? {
                println!(
                    "pass {}: chip {chip} CAB{cab} clock {:.0} Hz, aim {:.0} Hz, codes {:02X?} ({}-byte update), measured {:.0} Hz ({:+.2} % vs {freq:.0})",
                    p.pass,
                    p.clock_hz,
                    p.aim_hz,
                    p.caps,
                    p.sent_bytes,
                    p.measured_hz,
                    p.error * 100.0
                );
            }
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Duty {
            chip,
            duty,
            cab,
            passes,
            spi_hz,
        } => {
            let (board, mut state) = open_with_state(spi_hz, &state_file)?;
            let result =
                aarnn_an231::control::tune_comparator(&board, &mut state, chip, duty, cab, passes);
            state.save(&state_file).map_err(|e| e.to_string())?;
            for p in result.map_err(|e| e.to_string())? {
                println!(
                    "pass {}: chip {chip} CAB{cab} aim {:.3}, C0/C1 {:02X}/{:02X} ({}-byte update), measured duty {:.3} at {:.0} Hz (target {duty:.3})",
                    p.pass, p.aim, p.c0, p.c1, p.sent_bytes, p.measured_duty, p.measured_hz
                );
            }
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Heal { spi_hz } => {
            let (board, mut state) = open_with_state(spi_hz, &state_file)?;
            let result = aarnn_an231::control::heal(&board, &mut state);
            state.save(&state_file).map_err(|e| e.to_string())?;
            println!("{}", json(&result.map_err(|e| e.to_string())?)?);
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Serve {
            listen,
            initial_ahf,
            check_ms,
            spi_hz,
        } => {
            let mut service = aarnn_an231::service::Service::new(spi_hz, &state_file)
                .map_err(|e| e.to_string())?;
            if let Some(ahf) = &initial_ahf {
                service.initialise(ahf);
            }
            service
                .run(&listen, std::time::Duration::from_millis(check_ms))
                .map_err(|e| e.to_string())?;
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Poke {
            chip,
            bank,
            byte,
            value,
            clk,
            experimental,
            spi_hz,
        } => {
            use aarnn_an231::config::Control;
            let allowed = match bank {
                0x03..=0x0A => byte < 32,
                0x00 => experimental && (4..=17).contains(&byte),
                _ => false,
            };
            if !allowed {
                return Err(format!(
                    "refusing bank {bank:02X} byte {byte}: CAB banks 03-0A, or bank 00 bytes 4-17 with --experimental"
                ));
            }
            let (board, mut state) = open_with_state(spi_hz, &state_file)?;
            let mut target = state.image(chip).map_err(|e| e.to_string())?;
            let before = target.get(bank, byte);
            target.set(bank, byte, value).map_err(|e| e.to_string())?;
            let control = Control(
                Control::END_EXECUTE
                    | if clk {
                        Control::WRITE_DATA_CLK
                    } else {
                        Control::WRITE_DATA
                    },
            );
            let Some(plan) = state
                .plan_with(chip, &target, control)
                .map_err(|e| e.to_string())?
            else {
                println!("chip {chip} bank {bank:02X} byte {byte} already {value:02X}");
                return Ok(());
            };
            let status = apply_and_save(&board, &mut state, &plan, &state_file)?;
            println!(
                "chip {chip} bank {bank:02X} byte {byte}: {before:02X?} -> {value:02X} (control {:02X}, {} bytes) status {status:?}",
                control.0,
                plan.stream.len()
            );
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Latency {
            chip,
            file,
            a_chip,
            b_chip,
            repeats,
            trace,
            spi_hz,
        } => {
            use aarnn_an231::pika::pins;
            let (stream, _) = load(&file)?;
            let (board, mut state) = open_with_state(spi_hz, &state_file)?;
            if state.needs_heal {
                return Err("the chips may differ from the record: run `pika heal` first".into());
            }
            let original = state.image(chip).map_err(|e| e.to_string())?;
            let a = chip_image(&stream, a_chip)?.replacing(&original);
            let b = chip_image(&stream, b_chip)?.replacing(&original);
            for (name, image) in [("a", &a), ("b", &b)] {
                let routing = routing_banks(image, &original);
                if !routing.is_empty() {
                    return Err(format!(
                        "refusing: target {name} writes IO/routing banks {routing:02X?}; latency runs only change CAMs"
                    ));
                }
            }
            let pin = pins::IO5.get(chip).ok_or("chip out of range")?.0;
            println!("target,stream_bytes,transfer_us,settle_us,final_hz");
            let mut outcome = Ok(());
            for i in 0..repeats * 2 {
                let target = if i % 2 == 0 { &b } else { &a };
                let Some(plan) = state.plan(chip, target).map_err(|e| e.to_string())? else {
                    continue;
                };
                let start = std::time::Instant::now();
                board
                    .write_stream_raw(&plan.stream)
                    .map_err(|e| e.to_string())?;
                let transfer_us = start.elapsed().as_micros();
                // One continuous burst straight after the frame (~5 ms).
                let (burst, burst_d) = board.gpio.sample(70_000);
                let dt = burst_d.as_secs_f64() / burst.len() as f64;
                let status = board.status();
                if !(status.err_b && status.activate) {
                    state.needs_heal = true;
                    outcome = Err(format!(
                        "update rejected at {spi_hz} Hz: {status:?}; run `pika heal`"
                    ));
                    break;
                }
                state.commit(&plan).map_err(|e| e.to_string())?;
                // Settled frequency from separately timed chunks afterwards.
                let final_hz = board
                    .measure_io5(20, 20_000, 3)
                    .iter()
                    .find(|e| e.pin == pin)
                    .ok_or("pin")?
                    .freq_hz;
                // Debounced rising edges in the burst; the first period that
                // matches the final frequency (within 3 %) marks the change.
                let mask = 1u32 << pin;
                let mut rises = Vec::new();
                let mut stable = burst[0] & mask != 0;
                let mut cand = stable;
                let mut run = 0usize;
                for (k, w) in burst.iter().enumerate() {
                    let level = w & mask != 0;
                    if level == cand {
                        run += 1;
                    } else {
                        cand = level;
                        run = 1;
                    }
                    if cand != stable && run >= 3 {
                        stable = cand;
                        if stable {
                            rises.push(k);
                        }
                    }
                }
                let period_hz = |w: &[usize]| 1.0 / ((w[1] - w[0]) as f64 * dt);
                let effect_s = rises
                    .windows(2)
                    .find(|w| (period_hz(w) - final_hz).abs() <= 0.03 * final_hz)
                    .map(|w| w[0] as f64 * dt);
                if trace && i == 0 {
                    for w in rises.windows(2).take(12) {
                        eprintln!(
                            "rise at {:7.1} us after the frame, period -> {:9.0} Hz",
                            w[0] as f64 * dt * 1e6,
                            period_hz(w)
                        );
                    }
                }
                let settle_s = transfer_us as f64 / 1e6 + effect_s.unwrap_or(f64::NAN);
                println!(
                    "{},{},{transfer_us},{:.0},{final_hz:.0}",
                    if i % 2 == 0 { "b" } else { "a" },
                    plan.stream.len(),
                    settle_s * 1e6
                );
            }
            if !state.needs_heal
                && let Some(plan) = state.plan(chip, &original).map_err(|e| e.to_string())?
            {
                apply_and_save(&board, &mut state, &plan, &state_file)?;
            }
            state.save(&state_file).map_err(|e| e.to_string())?;
            outcome?;
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Sweep {
            chip,
            bank,
            byte,
            from,
            to,
            step,
            settle_ms,
            pin: io5_pin,
            spi_hz,
        } => {
            if !(0x03..=0x0A).contains(&bank) || byte >= 32 || from == 0 || step == 0 {
                return Err("sweeps are limited to CAB banks 03-0A, bytes 0-31, codes >= 1".into());
            }
            let (board, mut state) = open_with_state(spi_hz, &state_file)?;
            let original = state.image(chip).map_err(|e| e.to_string())?;
            let Some(orig_value) = original.get(bank, byte) else {
                return Err(format!(
                    "chip {chip} bank {bank:02X} byte {byte} is not part of its configuration"
                ));
            };
            let pin = aarnn_an231::control::io5_line(chip, io5_pin).map_err(|e| e.to_string())?;
            let apply = |value: u8, state: &mut BoardState| -> Result<(), String> {
                let mut target = state.image(chip).map_err(|e| e.to_string())?;
                target.set(bank, byte, value).map_err(|e| e.to_string())?;
                if let Some(plan) = state.plan(chip, &target).map_err(|e| e.to_string())? {
                    aarnn_an231::control::apply(&board, state, &plan)
                        .map_err(|e| format!("code {value}: {e}"))?;
                }
                Ok(())
            };
            let mut values = Vec::new();
            let mut v = u16::from(from);
            while v <= u16::from(to) {
                values.push(v as u8);
                v += u16::from(step);
            }
            let mut result = Ok(());
            println!("code,freq_hz,high_fraction");
            for value in values {
                if let Err(e) = apply(value, &mut state) {
                    result = Err(e);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(settle_ms));
                let est = board.measure_io5(20, 20_000, 3);
                let e = est.iter().find(|e| e.pin == pin).ok_or("pin")?;
                println!("{value},{:.1},{:.3}", e.freq_hz, e.high_fraction);
            }
            // Always put the original value back, then persist what the chip holds.
            let restored = apply(orig_value, &mut state);
            state.save(&state_file).map_err(|e| e.to_string())?;
            restored?;
            result?;
            eprintln!("restored bank {bank:02X} byte {byte} to {orig_value:02X}");
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
