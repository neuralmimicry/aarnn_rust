// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Okika's exported Pi.Ka sample configurations (github.com/okikajre/pikapy,
//! MIT-0) parse into the documented structure and re-serialise byte for byte.

use aarnn_an231::config::{
    AN231E04_ID, Block, ConfigStream, Control, Header, ahf_bytes, parse_update,
};
use aarnn_an231::image::{ConfigImage, encoded_len};
use aarnn_an231::manager::BoardState;

const FILES: [&str; 5] = [
    "okika_4osc.ahf",
    "okika_4osc_dig.ahf",
    "okika_4osc_comp.ahf",
    "okika_4osc_sq.ahf",
    "okika_4osc_sawsq.ahf",
];

fn read(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn stream(name: &str) -> (ConfigStream, Vec<u8>) {
    let raw = ahf_bytes(&read(name)).unwrap();
    (
        ConfigStream::parse(&raw).unwrap_or_else(|e| panic!("{name}: {e}")),
        raw,
    )
}

#[test]
fn every_sample_round_trips_byte_for_byte() {
    for name in FILES {
        let (s, raw) = stream(name);
        assert_eq!(s.to_bytes().unwrap(), raw, "{name}");
        assert_eq!(s.leading_nulls, 5, "{name}");
        assert_eq!(s.frames.len(), 4, "{name}: four FPAAs on a Pi.Ka");
        for (i, frame) in s.frames.iter().enumerate() {
            assert_eq!(
                frame.header,
                Header::Primary {
                    device_id: AN231E04_ID,
                    addr1: (i + 1) as u8
                },
                "{name}: ADDR1 counts from 1 along the chain"
            );
            assert_eq!(
                frame.control,
                Control(0xC1),
                "{name}: END_EXECUTE | PULLUPS | WRITE_DATA_CLK"
            );
        }
    }
}

#[test]
fn four_oscillators_differ_only_in_cab1_capacitors() {
    let (s, _) = stream("okika_4osc.ahf");
    let images: Vec<ConfigImage> = s
        .frames
        .iter()
        .map(|f| ConfigImage::from_frame(f).unwrap())
        .collect();
    for other in &images[1..] {
        let changes = images[0].changes(other);
        assert_eq!(changes.len(), 8, "only the 8 oscillator bytes differ");
        assert!(
            changes
                .iter()
                .all(|(bank, byte, _, _)| *bank == 0x03 && *byte < 8),
            "CAB1 bank A bytes 0-7"
        );
        let update = images[0].diff(other);
        assert_eq!(update.len(), 1);
        assert_eq!(
            (update[0].bank, update[0].byte, update[0].data.len()),
            (0x03, 0, 8)
        );
        assert_eq!(
            encoded_len(&update),
            12,
            "an 8-byte retune is a 12-byte block"
        );
    }
    // FPAA0 at 80 kHz: the exact capacitor codes Okika's tool wrote.
    let cab1: Vec<u8> = (0..8).map(|b| images[0].get(0x03, b).unwrap()).collect();
    assert_eq!(cab1, [0xEF, 0xEE, 0x02, 0x3C, 0xEA, 0xEA, 0x3B, 0x02]);
}

#[test]
fn blocks_span_banks_linearly() {
    // Okika's 4osc writes 20 bytes from bank 03 byte 13: bank 03 bytes 13-31
    // then bank 04 byte 0.
    let (s, _) = stream("okika_4osc.ahf");
    let block = s.frames[0]
        .blocks
        .iter()
        .find(|b| b.bank == 0x03 && b.byte == 13)
        .unwrap();
    assert_eq!(block.data.len(), 20);
    let image = ConfigImage::from_frame(&s.frames[0]).unwrap();
    assert_eq!(image.get(0x04, 0), Some(block.data[19]));
}

#[test]
fn image_blocks_rebuild_the_same_image_and_never_grow() {
    for name in FILES {
        let (s, _) = stream(name);
        for frame in &s.frames {
            let image = ConfigImage::from_frame(frame).unwrap();
            let mut rebuilt = ConfigImage::default();
            rebuilt.apply_blocks(&image.to_blocks()).unwrap();
            assert_eq!(rebuilt, image, "{name}");
            assert!(
                encoded_len(&image.to_blocks()) <= encoded_len(&frame.blocks),
                "{name}"
            );
        }
    }
}

#[test]
fn manager_plans_commits_and_persists_a_retune() {
    let (s, raw) = stream("okika_4osc.ahf");
    let mut state = BoardState::from_primary(&s, &raw).unwrap();
    let target = ConfigImage::from_frame(&s.frames[1]).unwrap(); // FPAA1's 150 kHz oscillator
    let plan = state
        .plan(0, &target)
        .unwrap()
        .expect("FPAA0 differs from FPAA1");
    assert_eq!(plan.changed_bytes, 8);
    // D5, ADDR1 of FPAA0, END_EXECUTE, one 8-byte block, 00.
    assert_eq!(&plan.stream[..3], &[0xD5, 0x01, Control::END_EXECUTE]);
    assert_eq!(plan.stream.len(), 3 + 12 + 1);
    assert_eq!(*plan.stream.last().unwrap(), 0);
    assert_eq!(parse_update(&plan.stream).unwrap(), plan.frame);
    assert!(
        plan.stream.len() * 20 < state.primary_bytes(),
        "far smaller than a full reconfiguration"
    );

    state.commit(&plan).unwrap();
    assert_eq!(state.image(0).unwrap(), target);
    assert!(
        state.plan(0, &target).unwrap().is_none(),
        "nothing left to do"
    );
    assert_eq!(state.updates_applied, 1);

    let dir = std::env::temp_dir().join(format!("an231-state-{}", std::process::id()));
    let path = dir.join("board.json");
    state.save(&path).unwrap();
    assert_eq!(BoardState::load(&path).unwrap(), state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn malformed_streams_are_rejected() {
    // Wrong terminator.
    let bad = [
        0, 0xD5, 0xB7, 0x20, 0x01, 0x00, 0x01, 0xC1, 0x80, 0x03, 0x01, 0x55, 0x2B, 0,
    ];
    assert!(ConfigStream::parse(&bad).is_err());
    // Truncated block.
    let short = [
        0, 0xD5, 0xB7, 0x20, 0x01, 0x00, 0x01, 0xC1, 0x80, 0x03, 0x05, 0x55,
    ];
    assert!(ConfigStream::parse(&short).is_err());
    // Write into a factory-reserved bank.
    let reserved = [
        0, 0xD5, 0xB7, 0x20, 0x01, 0x00, 0x01, 0xC1, 0x80, 0x0C, 0x01, 0x55, 0x2A, 0,
    ];
    assert!(ConfigStream::parse(&reserved).is_err());
    assert!(Block::new(0x20, 0, vec![1]).is_err());
}

#[test]
fn restore_plans_replay_live_changes_after_a_heal() {
    let (s, raw) = stream("okika_4osc.ahf");
    let mut state = BoardState::from_primary(&s, &raw).unwrap();
    assert_eq!(
        state.primary_stream, raw,
        "the primary stream is kept for healing"
    );
    assert!(
        state.restore_plans().unwrap().is_empty(),
        "nothing changed yet"
    );
    // Retune FPAA0 (capacitors and Clock0) the way `pika osc --allow-clock` does.
    let mut target = state.image(0).unwrap();
    target.set(0x00, 7, 0x10).unwrap();
    target.set(0x03, 3, 0x30).unwrap();
    let plan = state
        .plan_with(
            0,
            &target,
            Control(Control::END_EXECUTE | Control::WRITE_DATA_CLK),
        )
        .unwrap()
        .unwrap();
    state.commit(&plan).unwrap();
    let plans = state.restore_plans().unwrap();
    assert_eq!(plans.len(), 1, "only FPAA0 differs from the primary");
    assert_eq!(plans[0].chip, 0);
    assert_eq!(
        plans[0].frame.control.write_mode(),
        Control::WRITE_DATA_CLK,
        "clock bytes need WRITE_DATA_CLK"
    );
    let mut healed = ConfigImage::from_frame(&s.frames[0]).unwrap();
    healed.apply_blocks(&plans[0].frame.blocks).unwrap();
    assert_eq!(healed, state.image(0).unwrap());
}
