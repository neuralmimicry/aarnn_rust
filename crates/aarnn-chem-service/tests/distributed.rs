// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! T0 over loopback: tiles spread over 1 to 3 worker processes end with the
//! same bits as the whole grid in one process, also when a tile moves
//! between workers mid-run and when a worker is killed and its tiles are
//! rebuilt from the checkpoint and the frames since, with two worlds sharing
//! the workers. chem-bench runs the cases.

use std::process::Command;

#[test]
fn workers_give_the_same_bits_as_the_whole_grid() {
    let out = Command::new(env!("CARGO_BIN_EXE_chem-bench"))
        .args(["--workers", "1,2,3", "--frames", "6", "--h-mm", "0.5"])
        .output()
        .expect("run chem-bench");
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let rows: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).expect("one JSON object per line"))
        .collect();
    let of = |t: &str| rows.iter().filter(|r| r["test"] == t).collect::<Vec<_>>();
    // fixed and adaptive halo for each worker count
    assert_eq!(of("t1").len(), 6, "{text}");
    assert!(of("t1").iter().all(|r| r["t0_identical"] == true), "{text}");
    // the sources moved something: the field is not its initial state
    assert!(of("reference")[0]["substeps"].as_u64() > Some(0));
    let handoffs = of("handoff");
    assert_eq!(handoffs.len(), 2, "{text}");
    for r in handoffs {
        assert_eq!(r["worker_killed"], true, "{r}");
        assert_eq!(r["replayed_frames"], 3, "{r}");
        assert_eq!(r["moved_identical"], true, "{r}");
        assert_eq!(r["recovered_identical"], true, "{r}");
    }
}
