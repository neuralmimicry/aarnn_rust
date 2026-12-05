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
    /// `target`, check ERR_B/ACTIVATE, and record it.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Update {
        #[arg(long)]
        chip: usize,
        target: PathBuf,
        #[arg(long, default_value_t = 0)]
        target_chip: usize,
        #[arg(long, default_value_t = 4_000_000)]
        spi_hz: u32,
    },
    /// Estimate the frequency on each IO5 line.
    #[cfg(all(feature = "pika", target_os = "linux"))]
    Measure {
        #[arg(long, default_value_t = 2_000_000)]
        samples: usize,
        #[arg(long, default_value_t = 3)]
        debounce: usize,
    },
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
            let image = chip_image(&load(&target)?.0, target_chip)?;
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
            spi_hz,
        } => {
            let mut state = BoardState::load(&state_file)
                .map_err(|e| format!("{}: {e}", state_file.display()))?;
            let image = chip_image(&load(&target)?.0, target_chip)?;
            let Some(plan) = state.plan(chip, &image).map_err(|e| e.to_string())? else {
                println!("chip {chip} already holds that configuration");
                return Ok(());
            };
            let board = aarnn_an231::pika::PikaBoard::open(spi_hz).map_err(|e| e.to_string())?;
            let start = std::time::Instant::now();
            let status = board
                .write_stream(&plan.stream)
                .map_err(|e| e.to_string())?;
            let elapsed_us = start.elapsed().as_micros();
            if !(status.err_b && status.activate) {
                return Err(format!("update rejected, state unchanged: {status:?}"));
            }
            state.commit(&plan).map_err(|e| e.to_string())?;
            state.save(&state_file).map_err(|e| e.to_string())?;
            println!(
                "chip {chip}: {} bytes changed with a {}-byte update in {elapsed_us} us; status {status:?}",
                plan.changed_bytes,
                plan.stream.len()
            );
        }
        #[cfg(all(feature = "pika", target_os = "linux"))]
        Command::Measure { samples, debounce } => {
            use aarnn_an231::pika::pins;
            let board = aarnn_an231::pika::PikaBoard::open(1_000_000).map_err(|e| e.to_string())?;
            let (words, elapsed) = board.gpio.sample(samples);
            let pin_list: Vec<u8> = pins::IO5.iter().flat_map(|(p, n)| [*p, *n]).collect();
            let est =
                aarnn_an231::measure::estimate(&words, elapsed.as_secs_f64(), &pin_list, debounce);
            let rate = samples as f64 / elapsed.as_secs_f64();
            println!(
                "{samples} samples in {:.3} ms ({:.2} MS/s)",
                elapsed.as_secs_f64() * 1e3,
                rate / 1e6
            );
            for (i, (p, n)) in pins::IO5.iter().enumerate() {
                let ep = est.iter().find(|e| e.pin == *p).ok_or("pin")?;
                let en = est.iter().find(|e| e.pin == *n).ok_or("pin")?;
                println!(
                    "FPAA{i}: IO5P {:9.1} Hz (high {:.2})  IO5N {:9.1} Hz (high {:.2})",
                    ep.freq_hz, ep.high_fraction, en.freq_hz, en.high_fraction
                );
            }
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
