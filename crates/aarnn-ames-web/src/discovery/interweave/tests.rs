// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.

use std::path::PathBuf;

use aarnn_fpaa_orchestrator::circuit::body_hash;

use super::*;
use crate::store::content_hash;

fn data() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data")
}

fn entry_from(record: CircuitRecord, id: &str) -> Arc<CircuitEntry> {
    Arc::new(CircuitEntry {
        id: id.into(),
        hash: content_hash(&record),
        body: body_hash(&record),
        record,
        file: PathBuf::from(format!("{id}.json")),
        mtime: None,
        size: 0,
    })
}

fn entry(dir: &str, id: &str) -> Arc<CircuitEntry> {
    let p = data().join(dir).join(format!("{id}.json"));
    let record: CircuitRecord = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
    entry_from(record, id)
}

const SIM_LO: &str = "osc-c1-cab1-740ab89de18315b0"; // 13.41 Hz, layer 0
const SIM_HI: &str = "osc-c0-cab1-aef623372a3f3557"; // 24.97 Hz, layer 3
const HW_ORG_OLD: &str = "osc-c1-cab1-22b66ebc45c82ec5"; // 8.44 Hz
const HW_ORG: &str = "osc-c1-cab1-3f2ef62018589a17"; // 7.88 Hz (in use)
const HW_ENT_OLD: &str = "osc-c1-cab1-93800f136bd2a669"; // 27.25 Hz
const HW_ENT: &str = "osc-c1-cab1-d695ffca5bc158c1"; // 28.47 Hz (in use)

fn all_entries() -> Vec<Arc<CircuitEntry>> {
    let mut v = vec![entry("circuits-sim", SIM_LO), entry("circuits-sim", SIM_HI)];
    for id in [HW_ORG_OLD, HW_ORG, HW_ENT_OLD, HW_ENT] {
        v.push(entry("circuits-hw", id));
    }
    v
}

fn group_of(entries: &[Arc<CircuitEntry>], cfg: &InterweaveConfig) -> Group {
    let members: Vec<Candidate> = entries
        .iter()
        .map(|e| {
            let topology = match physics::classify(e.record.spice.as_ref().unwrap()) {
                Class::Oscillator(t) => t,
                other => panic!("{other:?}"),
            };
            Candidate {
                entry: e.clone(),
                topology,
                f_hz: e.record.spice_check.as_ref().unwrap().simulated_hz.unwrap(),
                supply: "VCC/VEE".into(),
            }
        })
        .collect();
    let hash = membership_hash(&members, cfg);
    Group {
        key: "test".into(),
        members,
        hash,
    }
}

/// ngspice on this machine (the CI runner installs it when it can).
fn ngspice() -> Option<String> {
    std::process::Command::new("ngspice")
        .arg("-v")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|_| "ngspice".to_string())
}

/// A threshold that accepts any saving (and, within the guards, small
/// losses): tests that must reach the end of the path use it.
const ANY_SAVING: f64 = -100.0;

/// No combined records in the store.
static NO_RECORDS: BTreeMap<String, String> = BTreeMap::new();

fn ctx<'a>(
    cfg: &'a InterweaveConfig,
    mode: Mode,
    spice: Option<&'a str>,
    cancel: &'a AtomicBool,
) -> EvalContext<'a> {
    EvalContext {
        cfg,
        mode,
        spice,
        cancel,
        now: 1_800_000_000.0,
        existing: &NO_RECORDS,
    }
}

// ---------------------------------------------------------------- grouping

#[test]
fn only_working_in_use_oscillators_are_candidates_and_every_exclusion_says_why() {
    let (cands, excluded) = select(&all_entries());
    let ids: Vec<&str> = cands.iter().map(|c| c.entry.id.as_str()).collect();
    assert_eq!(ids, vec![SIM_HI, HW_ORG, SIM_LO, HW_ENT]);
    assert_eq!(excluded.len(), 2);
    for (id, by) in [(HW_ORG_OLD, HW_ORG), (HW_ENT_OLD, HW_ENT)] {
        let x = excluded.iter().find(|x| x.id == id).unwrap();
        assert!(
            x.reason.contains("superseded") && x.reason.contains(by),
            "{x:?}"
        );
    }
}

#[test]
fn failing_combined_driven_and_duplicate_circuits_are_excluded() {
    let base = entry("circuits-sim", SIM_LO).record.clone();
    // Fails the functional verdict.
    let mut weak = base.clone();
    weak.evidence.reward = weak.evidence.baseline_reward.unwrap();
    weak.aarnn.context = "Context { kind: Entrain, band: 1, size: 8 }".into();
    // A combined board.
    let mut combined = base.clone();
    combined.interwoven = Some(json!({}));
    combined.aarnn.context = "Context { kind: Entrain, band: 2, size: 8 }".into();
    // Driven: a source in the netlist.
    let mut driven = base.clone();
    driven
        .spice
        .as_mut()
        .unwrap()
        .netlist
        .push_str("VSIG SIG 0 0\n");
    driven.aarnn.context = "Context { kind: Entrain, band: 3, size: 8 }".into();
    // The same circuit as the original under another context.
    let mut dup = base.clone();
    dup.aarnn.context = "Context { kind: Entrain, band: 4, size: 8 }".into();
    let entries = vec![
        entry_from(base, "a-orig"),
        entry_from(weak, "b-weak"),
        entry_from(combined, "c-combined"),
        entry_from(driven, "d-driven"),
        entry_from(dup, "e-dup"),
    ];
    let (cands, excluded) = select(&entries);
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0].entry.id, "a-orig");
    let why = |id: &str| {
        excluded
            .iter()
            .find(|x| x.id == id)
            .map(|x| x.reason.clone())
            .unwrap()
    };
    assert!(why("b-weak").contains("functional verdict"));
    assert!(why("c-combined").contains("combined board itself"));
    assert!(
        why("d-driven").contains("not separable"),
        "{}",
        why("d-driven")
    );
    assert!(why("e-dup").contains("same PCB circuit as a-orig"));
}

#[test]
fn groups_keep_kernel_substrate_and_supply_apart() {
    let cfg = InterweaveConfig::default();
    let (cands, _) = select(&all_entries());
    let gs = groups(cands, &cfg);
    let keys: Vec<&str> = gs.iter().map(|g| g.key.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "fpaa_rhythm|fpaa_hardware|oscillator|VCC/VEE",
            "fpaa_rhythm|fpaa_simulated|oscillator|VCC/VEE"
        ]
    );
    // Ordered by frequency inside a group.
    let sim: Vec<&str> = gs[1].members.iter().map(|c| c.entry.id.as_str()).collect();
    assert_eq!(sim, vec![SIM_LO, SIM_HI]);
    let hw: Vec<&str> = gs[0].members.iter().map(|c| c.entry.id.as_str()).collect();
    assert_eq!(hw, vec![HW_ORG, HW_ENT]);
}

#[test]
fn a_large_set_is_dealt_out_by_frequency() {
    let cfg = InterweaveConfig {
        max_members: 2,
        ..InterweaveConfig::default()
    };
    let base = entry("circuits-sim", SIM_LO);
    let (cands, _) = select(std::slice::from_ref(&base));
    let mut set = Vec::new();
    for (i, f) in [30.0, 10.0, 50.0, 20.0, 40.0].into_iter().enumerate() {
        let mut r = base.record.clone();
        r.title = format!("copy {i}");
        let mut c = cands[0].clone();
        c.entry = entry_from(r, &format!("m{i}"));
        c.f_hz = f;
        set.push(c);
    }
    let gs = groups(set, &cfg);
    let fs: Vec<Vec<f64>> = gs
        .iter()
        .map(|g| g.members.iter().map(|c| c.f_hz).collect())
        .collect();
    assert_eq!(fs, vec![vec![10.0, 40.0], vec![20.0, 50.0], vec![30.0]]);
    assert!(gs[0].key.ends_with("#1/3") && gs[2].key.ends_with("#3/3"));
}

#[test]
fn the_membership_hash_follows_members_and_knobs_only() {
    let cfg = InterweaveConfig::default();
    let es = all_entries();
    let a = group_of(&[es[0].clone(), es[1].clone()], &cfg);
    let b = group_of(&[es[1].clone(), es[0].clone()], &cfg);
    assert_eq!(a.hash, b.hash, "order does not matter");
    let c = group_of(&[es[0].clone(), es[3].clone()], &cfg);
    assert_ne!(a.hash, c.hash, "membership does");
    let stricter = InterweaveConfig {
        crosstalk_max: 0.02,
        ..cfg.clone()
    };
    assert_ne!(
        a.hash,
        group_of(&[es[0].clone(), es[1].clone()], &stricter).hash
    );
    let less_often = InterweaveConfig {
        every: Duration::from_secs(60),
        max_groups: 7,
        ..cfg
    };
    assert_eq!(
        a.hash,
        group_of(&[es[0].clone(), es[1].clone()], &less_often).hash,
        "scheduling knobs do not change a decision"
    );
}

// ---------------------------------------------------------------- scheduling

#[test]
fn passes_run_when_due_in_the_mode_discovery_allows() {
    let every = Duration::from_secs(21_600);
    assert!(due(0.0, 1.0e9, every), "first pass at once");
    assert!(!due(1.0e9, 1.0e9 + 21_599.0, every));
    assert!(due(1.0e9, 1.0e9 + 21_600.0, every));

    let follow = InterweaveConfig::default();
    assert_eq!(follow.effective_mode(Mode::Off), Mode::Off);
    assert_eq!(follow.effective_mode(Mode::Plan), Mode::Plan);
    assert_eq!(follow.effective_mode(Mode::Run), Mode::Run);
    let plan = InterweaveConfig {
        mode: Some(Mode::Plan),
        ..InterweaveConfig::default()
    };
    assert_eq!(plan.effective_mode(Mode::Run), Mode::Plan);
    let run = InterweaveConfig {
        mode: Some(Mode::Run),
        ..InterweaveConfig::default()
    };
    assert_eq!(run.effective_mode(Mode::Plan), Mode::Plan, "capped");
    assert_eq!(run.effective_mode(Mode::Off), Mode::Off);
    let off = InterweaveConfig {
        mode: Some(Mode::Off),
        ..InterweaveConfig::default()
    };
    assert_eq!(off.effective_mode(Mode::Run), Mode::Off);
    assert_eq!(parse_mode("RUN").unwrap(), Mode::Run);
    assert!(parse_mode("yes").is_err());
}

fn seen(verdict: Verdict, mode: Mode, attempts: u32) -> Seen {
    Seen {
        verdict,
        mode,
        attempts,
        unix_s: 0.0,
        evaluation: "iw-1".into(),
        group: "g".into(),
    }
}

#[test]
fn decided_memberships_are_skipped_until_they_change() {
    assert!(needs_evaluation(None, Mode::Plan, 3));
    for v in [
        Verdict::Merged,
        Verdict::AlreadyMerged,
        Verdict::NotSeparable,
        Verdict::NotBeneficial,
        Verdict::VerificationFailed,
        Verdict::LayoutFailed,
        Verdict::Unsupported,
    ] {
        assert!(
            !needs_evaluation(Some(&seen(v, Mode::Plan, 1)), Mode::Run, 3),
            "{v:?}"
        );
    }
    // A proposal is final in plan mode, verified once run mode can.
    let p = seen(Verdict::Proposed, Mode::Plan, 1);
    assert!(!needs_evaluation(Some(&p), Mode::Plan, 3));
    assert!(needs_evaluation(Some(&p), Mode::Run, 3));
    // Errors are retried a bounded number of times.
    assert!(needs_evaluation(
        Some(&seen(Verdict::Error, Mode::Run, 2)),
        Mode::Run,
        3
    ));
    assert!(!needs_evaluation(
        Some(&seen(Verdict::Error, Mode::Run, 3)),
        Mode::Run,
        3
    ));
}

#[test]
fn a_pass_is_recorded_with_one_decision_per_evaluation_and_survives_a_reload() {
    let mut s = State::default();
    let ev = |verdict| Evaluation {
        id: String::new(),
        unix_s: 5.0,
        mode: Mode::Run,
        group: "g".into(),
        membership_hash: "h".into(),
        members: vec![],
        verdict,
        summary: "x".into(),
        reasons: vec!["r".into()],
        design: None,
        benefit: None,
        verification: None,
        netlist: None,
        record: None,
        wall_s: 0.1,
    };
    let summary = PassSummary {
        unix_s: 5.0,
        ..PassSummary::default()
    };
    let mut first = [ev(Verdict::Error)];
    record_pass(&mut s, &summary, &mut first);
    // The caller's evaluation carries the id the state gave it (events are
    // sent from it).
    assert_eq!(first[0].id, "iw-1");
    assert_eq!(s.interweave.evaluations[0].id, "iw-1");
    assert_eq!(s.interweave.seen["h"].evaluation, "iw-1");
    assert_eq!(s.interweave.last_pass_unix_s, 5.0);
    record_pass(&mut s, &summary, &mut [ev(Verdict::Error)]);
    assert_eq!(s.interweave.seen["h"].attempts, 2);
    assert_eq!(s.interweave.passes, 2);
    assert_eq!(s.decisions.len(), 2);
    assert_eq!(s.decisions[0].kind, "interweave");
    record_pass(&mut s, &summary, &mut [ev(Verdict::Merged)]);
    assert_eq!(s.interweave.seen["h"].attempts, 1);
    assert_eq!(s.interweave.merged_total, 1);
    let back: State = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(back.interweave, s.interweave);
    // An unreadable interweave part never costs the rest of the state.
    let mut v = serde_json::to_value(&s).unwrap();
    v["interweave"] = json!({"passes": "many"});
    let back: State = serde_json::from_value(v).unwrap();
    assert_eq!(back.interweave, InterweaveState::default());
    assert_eq!(back.decisions.len(), 3);
    // And a state file from before interweaving loads.
    let mut v = serde_json::to_value(&s).unwrap();
    v.as_object_mut().unwrap().remove("interweave");
    let back: State = serde_json::from_value(v).unwrap();
    assert_eq!(back.interweave, InterweaveState::default());
}

#[test]
fn a_pass_cut_short_by_a_shutdown_does_not_count_towards_the_interval() {
    let mut s = State::default();
    let done = PassSummary {
        unix_s: 100.0,
        ..PassSummary::default()
    };
    record_pass(&mut s, &done, &mut []);
    assert_eq!(s.interweave.last_pass_unix_s, 100.0);
    let cut = PassSummary {
        unix_s: 200.0,
        cancelled: true,
        deferred: 2,
        ..PassSummary::default()
    };
    record_pass(&mut s, &cut, &mut []);
    // Recorded (so the view shows it), but the next start runs again.
    assert_eq!(s.interweave.passes, 2);
    assert_eq!(s.interweave.last_pass.as_ref().unwrap(), &cut);
    assert_eq!(s.interweave.last_pass_unix_s, 100.0);
    assert!(due(
        s.interweave.last_pass_unix_s,
        200.0,
        Duration::from_secs(100)
    ));
    // A summary saved before the field existed loads as not cancelled.
    let mut v = serde_json::to_value(&done).unwrap();
    v.as_object_mut().unwrap().remove("cancelled");
    let back: PassSummary = serde_json::from_value(v).unwrap();
    assert!(!back.cancelled);
}

#[test]
fn combined_records_are_found_by_the_members_they_carry() {
    let base = entry("circuits-sim", SIM_LO).record.clone();
    let mut combined = base.clone();
    combined.interwoven = Some(json!({
        "membership_hash": "a".repeat(64),
        "members": [{"body_hash": "b2"}, {"body_hash": "b1"}],
    }));
    let entries = vec![entry_from(base, "m"), entry_from(combined, "c")];
    let st = merged_in_store(&entries);
    assert_eq!(st.by_membership[&"a".repeat(64)], "c");
    assert_eq!(st.by_members[&members_key(["b1", "b2"])], "c");
    assert_eq!(members_key(["b2", "b1"]), "b1,b2");
    // Another group (other members dropped, other knobs) with the same
    // members is a duplicate; a different set is not.
    let mut other = entries[1].record.clone();
    other.interwoven = Some(json!({
        "membership_hash": "f".repeat(64),
        "members": [{"body_hash": "b1"}, {"body_hash": "b2"}],
    }));
    assert_eq!(st.duplicate_of(&other).as_deref(), Some("c"));
    other.interwoven = Some(json!({
        "membership_hash": "f".repeat(64),
        "members": [{"body_hash": "b1"}, {"body_hash": "b3"}],
    }));
    assert_eq!(st.duplicate_of(&other), None);
    // Same group hash: a duplicate whatever it carries.
    other.interwoven = Some(json!({
        "membership_hash": "a".repeat(64),
        "members": [{"body_hash": "b9"}, {"body_hash": "b8"}],
    }));
    assert_eq!(st.duplicate_of(&other).as_deref(), Some("c"));
}

#[test]
fn members_already_on_a_combined_board_are_not_merged_again() {
    // The pair is on a board made under other knobs (a different
    // membership hash): found before any SPICE (the binary does not exist).
    let cfg = InterweaveConfig {
        min_benefit_pct: ANY_SAVING,
        ..InterweaveConfig::default()
    };
    let (lo, hi) = (entry("circuits-sim", SIM_LO), entry("circuits-sim", SIM_HI));
    let g = group_of(&[lo.clone(), hi.clone()], &cfg);
    let existing: BTreeMap<String, String> = [(
        members_key([lo.body.as_str(), hi.body.as_str()]),
        "interwoven-earlier".to_string(),
    )]
    .into_iter()
    .collect();
    let cancel = AtomicBool::new(false);
    let c = EvalContext {
        existing: &existing,
        ..ctx(&cfg, Mode::Run, Some("/nonexistent/ngspice"), &cancel)
    };
    let out = evaluate(&g, &c);
    let ev = &out.evaluation;
    assert_eq!(ev.verdict, Verdict::AlreadyMerged, "{ev:#?}");
    assert_eq!(ev.record.as_deref(), Some("interwoven-earlier"));
    assert!(out.record.is_none() && ev.benefit.is_none() && ev.verification.is_none());
    assert!(!needs_evaluation(
        Some(&seen(Verdict::AlreadyMerged, Mode::Run, 1)),
        Mode::Run,
        3
    ));
}

#[test]
fn a_group_whose_kept_members_share_a_board_is_not_merged_again() {
    // 7.88, 8.44 and 28.47 Hz: one of the two close rhythms is dropped,
    // and the two kept are on a board already. The group's membership
    // hash differs from that board's, so only the kept members' bodies
    // find it, before any layout.
    let cfg = InterweaveConfig {
        min_benefit_pct: ANY_SAVING,
        ..InterweaveConfig::default()
    };
    let es = [
        entry("circuits-hw", HW_ORG),
        entry("circuits-hw", HW_ORG_OLD),
        entry("circuits-hw", HW_ENT),
    ];
    let g = group_of(&es, &cfg);
    let cancel = AtomicBool::new(false);
    let first = evaluate(&g, &ctx(&cfg, Mode::Plan, None, &cancel)).evaluation;
    let d = first.design.as_ref().unwrap();
    assert!(d.separable && d.dropped.len() == 1, "{d:#?}");
    let kept: Vec<&str> = d
        .selections
        .iter()
        .map(|s| es.iter().find(|e| e.id == s.member).unwrap().body.as_str())
        .collect();
    let existing: BTreeMap<String, String> = [(members_key(kept), "interwoven-pair".to_string())]
        .into_iter()
        .collect();
    let c = EvalContext {
        existing: &existing,
        ..ctx(&cfg, Mode::Plan, None, &cancel)
    };
    let out = evaluate(&g, &c);
    let ev = &out.evaluation;
    assert_eq!(ev.verdict, Verdict::AlreadyMerged, "{ev:#?}");
    assert_eq!(ev.record.as_deref(), Some("interwoven-pair"));
    assert!(ev.design.is_some() && ev.benefit.is_none() && ev.netlist.is_none());
}

#[test]
fn a_layout_that_runs_out_of_time_or_is_cancelled_is_retried() {
    let g = |cfg: &InterweaveConfig| {
        group_of(
            &[entry("circuits-sim", SIM_LO), entry("circuits-sim", SIM_HI)],
            cfg,
        )
    };
    // No time at all for place and route.
    let cfg = InterweaveConfig {
        layout_timeout: Duration::ZERO,
        ..InterweaveConfig::default()
    };
    let cancel = AtomicBool::new(false);
    let ev = evaluate(&g(&cfg), &ctx(&cfg, Mode::Plan, None, &cancel)).evaluation;
    assert_eq!(ev.verdict, Verdict::Error, "{ev:#?}");
    assert!(
        ev.summary.contains("not laid out in time"),
        "{}",
        ev.summary
    );
    assert!(ev.reasons[0].contains("did not finish"), "{:?}", ev.reasons);
    // Retried, up to the limit.
    assert!(needs_evaluation(
        Some(&seen(Verdict::Error, Mode::Plan, 1)),
        Mode::Plan,
        cfg.max_attempts
    ));
    // Shutting down: the same.
    let cfg = InterweaveConfig::default();
    let stopping = AtomicBool::new(true);
    let ev = evaluate(&g(&cfg), &ctx(&cfg, Mode::Plan, None, &stopping)).evaluation;
    assert_eq!(ev.verdict, Verdict::Error, "{ev:#?}");
    assert!(ev.reasons[0].contains("cancelled"), "{:?}", ev.reasons);
}

// ---------------------------------------------------------------- evaluation

#[test]
fn overlapping_bands_are_rejected_as_not_separable() {
    // The two Organise rhythms, 7.88 and 8.44 Hz: 7 % apart.
    let cfg = InterweaveConfig::default();
    let g = group_of(
        &[
            entry("circuits-hw", HW_ORG),
            entry("circuits-hw", HW_ORG_OLD),
        ],
        &cfg,
    );
    let cancel = AtomicBool::new(false);
    let out = evaluate(&g, &ctx(&cfg, Mode::Plan, None, &cancel));
    let ev = &out.evaluation;
    assert_eq!(ev.verdict, Verdict::NotSeparable, "{ev:#?}");
    assert!(out.record.is_none() && ev.benefit.is_none());
    let d = ev.design.as_ref().unwrap();
    assert!(!d.pairs[0].separable);
    assert!(!ev.reasons.is_empty());
}

#[test]
fn plan_mode_proposes_with_selection_and_benefit_but_never_simulates_or_stores() {
    let cfg = InterweaveConfig {
        min_benefit_pct: ANY_SAVING,
        ..InterweaveConfig::default()
    };
    let g = group_of(
        &[entry("circuits-sim", SIM_LO), entry("circuits-sim", SIM_HI)],
        &cfg,
    );
    let cancel = AtomicBool::new(false);
    // A binary that does not exist: plan mode must not call it.
    let out = evaluate(
        &g,
        &ctx(&cfg, Mode::Plan, Some("/nonexistent/ngspice"), &cancel),
    );
    let ev = &out.evaluation;
    eprintln!(
        "{}",
        serde_json::to_string_pretty(&evaluation_brief(ev)).unwrap()
    );
    eprintln!("{}", serde_json::to_string_pretty(&ev.benefit).unwrap());
    eprintln!("{}", serde_json::to_string_pretty(&ev.design).unwrap());
    assert!(out.record.is_none());
    assert!(ev.verification.is_none());
    assert_eq!(ev.mode, Mode::Plan);
    let d = ev.design.as_ref().unwrap();
    assert!(d.separable);
    let couplings: Vec<Coupling> = d.selections.iter().map(|s| s.coupling).collect();
    // The lower member is threatened from above (resistor), the upper one
    // from below (capacitor: integration favours low frequencies).
    assert_eq!(couplings, vec![Coupling::Resistor, Coupling::Capacitor]);
    assert!(ev.netlist.as_deref().unwrap().contains("CINJ_M2 IN M2_B_N"));
    let b = ev.benefit.as_ref().unwrap();
    assert!(b.combined.routes_cleanly() && b.beneficial);
    assert_eq!(b.separate.len(), 2);
    assert_eq!(ev.verdict, Verdict::Proposed, "{ev:#?}");
    assert!(ev.reasons.iter().any(|r| r.contains("plan mode")));
}

#[test]
fn run_mode_without_a_simulator_only_proposes() {
    // Any saving accepted, to reach the end of the plan path.
    let cfg = InterweaveConfig {
        min_benefit_pct: ANY_SAVING,
        ..InterweaveConfig::default()
    };
    let g = group_of(
        &[entry("circuits-sim", SIM_LO), entry("circuits-sim", SIM_HI)],
        &cfg,
    );
    let cancel = AtomicBool::new(false);
    let out = evaluate(&g, &ctx(&cfg, Mode::Run, None, &cancel));
    assert_eq!(out.evaluation.mode, Mode::Plan);
    assert_eq!(
        out.evaluation.verdict,
        Verdict::Proposed,
        "{:#?}",
        out.evaluation
    );
    assert!(
        out.evaluation
            .reasons
            .iter()
            .any(|r| r.contains("needs a SPICE binary"))
    );
}

#[test]
fn a_merge_that_saves_too_little_is_rejected_with_its_numbers() {
    // The two test oscillators are separable, but one board saves neither
    // area nor parts: the hub's place and route needs about as much room
    // for the combined board as for two, and the selectors and the
    // termination outweigh the header saved.
    let cfg = InterweaveConfig::default();
    let g = group_of(
        &[entry("circuits-sim", SIM_LO), entry("circuits-sim", SIM_HI)],
        &cfg,
    );
    let cancel = AtomicBool::new(false);
    let out = evaluate(&g, &ctx(&cfg, Mode::Run, ngspice().as_deref(), &cancel));
    let ev = &out.evaluation;
    assert_eq!(ev.verdict, Verdict::NotBeneficial, "{ev:#?}");
    assert!(out.record.is_none());
    assert!(
        ev.verification.is_none(),
        "not simulated once it cannot pay off"
    );
    let b = ev.benefit.as_ref().unwrap();
    eprintln!("{}", serde_json::to_string_pretty(b).unwrap());
    assert!(!b.beneficial);
    assert!(
        b.combined.routes_cleanly(),
        "it routes: the verdict is about benefit"
    );
    assert!(b.area_saved_pct < cfg.min_benefit_pct && b.parts_saved_pct < cfg.min_benefit_pct);
    assert_eq!((b.separate_total.parts, b.combined.parts), (28, 30));
    assert!(b.cost_saved_pct > 0.0, "one PCB and one header are cheaper");
    assert_eq!(b.power_saved_pct, 0.0, "two quads either way");
    assert!(
        ev.reasons
            .iter()
            .any(|r| r.contains("below the 15 % threshold"))
    );
}

// ---------------------------------------------------------------- ngspice

#[test]
fn two_oscillators_are_combined_and_verified_in_ngspice() {
    let Some(spice) = ngspice() else {
        eprintln!("ngspice not installed; skipping the interweave verification test");
        return;
    };
    // The pair is not worth one board at the default threshold (see
    // `the_test_pair_is_not_worth_one_board`): accept any saving here to
    // exercise verification and the record.
    let cfg = InterweaveConfig {
        min_benefit_pct: ANY_SAVING,
        ..InterweaveConfig::default()
    };
    let g = group_of(
        &[entry("circuits-sim", SIM_LO), entry("circuits-sim", SIM_HI)],
        &cfg,
    );
    let cancel = AtomicBool::new(false);
    let out = evaluate(&g, &ctx(&cfg, Mode::Run, Some(&spice), &cancel));
    let ev = &out.evaluation;
    let v = ev.verification.as_ref();
    eprintln!(
        "{}",
        serde_json::to_string_pretty(&evaluation_brief(ev)).unwrap()
    );
    if let Some(v) = v {
        eprintln!("{}", serde_json::to_string_pretty(&v.members).unwrap());
        for r in &v.runs {
            eprintln!(
                "{} | IN {:?} | {}",
                r.name,
                r.in_amplitude_v,
                serde_json::to_string(&r.members).unwrap()
            );
        }
    }
    assert_eq!(ev.verdict, Verdict::Merged, "{:#?}", ev.reasons);
    let v = v.unwrap();
    assert!(v.passed && v.worst_crosstalk <= cfg.crosstalk_max);
    for m in &v.members {
        assert!(m.captured, "{m:?}");
        assert!(m.worst_crosstalk.unwrap() <= cfg.crosstalk_max);
        let idle = m.f_idle_hz.unwrap();
        assert!((idle / m.f_alone_hz - 1.0).abs() < 5e-4, "{m:?}");
    }
    let r = out.record.unwrap();
    crate::store::validate_record(&r).unwrap();
    assert_eq!(r.aarnn.kernel, KIND);
    let sec: Section = serde_json::from_value(r.interwoven.clone().unwrap()).unwrap();
    assert_eq!(sec.members.len(), 2);
    assert_eq!(sec.members[0].id, SIM_LO);
    assert!(sec.members[1].kernel_portion.contains("hidden layer 3"));
    assert_eq!(sec.membership_hash, g.hash);
    // The waveform view shows each member's sine.
    assert_eq!(crate::spice::trace_nets(&r), vec!["M1_V2", "M2_V2"]);
    // A tampered section is refused.
    let mut bad = r.interwoven.clone().unwrap();
    bad["selections"][0]["passive"] = json!(false);
    assert!(validate_section(&bad).is_err());
    let mut no_section = r.clone();
    no_section.interwoven = None;
    assert!(crate::store::validate_record(&no_section).is_err());
}

#[test]
fn an_overlapping_pair_forced_onto_one_board_fails_in_ngspice() {
    // The physics says 7.88 and 8.44 Hz cannot share an input: put them on
    // one anyway, each with the smallest lock range that would capture
    // it, and SPICE shows the crosstalk the design predicted.
    let Some(spice) = ngspice() else {
        eprintln!("ngspice not installed; skipping");
        return;
    };
    // Small lock ranges lock slowly: allow the longer transient.
    let cfg = InterweaveConfig {
        max_sim_s: 120.0,
        ..InterweaveConfig::default()
    };
    let es = [
        entry("circuits-hw", HW_ORG),
        entry("circuits-hw", HW_ORG_OLD),
    ];
    let g = group_of(&es, &cfg);
    let cancel = AtomicBool::new(false);
    let vcfg = verify::VerifyConfig {
        binary: &spice,
        timeout: cfg.spice_timeout,
        cancel: &cancel,
        source_ohms: cfg.source_ohms,
        max_sim_s: cfg.max_sim_s,
        stimulus_v: cfg.stimulus_v,
        level_spread: cfg.level_spread,
        tolerances: cfg.tolerances(),
    };
    let mut phys = Vec::new();
    let mut base = Vec::new();
    for c in &g.members {
        let mut m =
            MemberPhysics::from_record(&c.entry.id, &c.entry.record, c.topology.clone()).unwrap();
        let b = verify::baseline(&c.entry.id, &c.entry.record, &c.topology, &vcfg).unwrap();
        m.amplitude_v = b.inject_v;
        m.f_pcb_hz = b.f_hz;
        phys.push(m);
        base.push(b);
    }
    let design = physics::design(&phys, &cfg.design_params());
    assert!(!design.separable);
    let forced = |m: &MemberPhysics, s: &physics::Selection| {
        physics::injection(
            m,
            Coupling::Resistor,
            1.25 * s.lambdas.required,
            cfg.stimulus_v,
        )
    };
    let inputs: Vec<synth::MemberInput<'_>> = g
        .members
        .iter()
        .zip(&design.selections)
        .zip(&phys)
        .map(|((c, s), m)| synth::MemberInput {
            id: &c.entry.id,
            record: &c.entry.record,
            topology: &c.topology,
            coupling: Coupling::Resistor,
            value_si: forced(m, s).0,
        })
        .collect();
    let merged = synth::synthesise(&inputs, "forced", false).unwrap();
    let vm: Vec<verify::VMember<'_>> = design
        .selections
        .iter()
        .zip(&merged.members)
        .zip(phys.iter().zip(&base))
        .map(|((s, map), (m, b))| verify::VMember {
            id: &m.id,
            f_req_hz: m.f_req_hz,
            tol: m.tol,
            f_chip_hz: m.f_chip_hz,
            lambda_required: s.lambdas.required,
            lambda_design: forced(m, s).1,
            primary: map.primary.clone(),
            quadrature: map.quadrature.clone(),
            baseline: b.clone(),
        })
        .collect();
    let r_load = 1.0
        / (1.0 / synth::TERMINATION_OHMS + inputs.iter().map(|i| 1.0 / i.value_si).sum::<f64>());
    let v = verify::verify(&merged.spice.netlist, &vm, r_load, &vcfg).unwrap();
    eprintln!("{}", serde_json::to_string_pretty(&v.members).unwrap());
    eprintln!("{:#?}", v.failures);
    assert!(!v.passed);
    assert!(
        v.worst_crosstalk > cfg.crosstalk_max,
        "{}",
        v.worst_crosstalk
    );
    assert!(v.failures.iter().any(|f| f.contains("crosstalk")));
}

#[test]
fn the_hardware_pair_is_verified_too() {
    // 7.88 and 28.47 Hz, measured on a chip: a wider spacing and a slower
    // member (longer lock times) than the simulated pair.
    let Some(spice) = ngspice() else {
        eprintln!("ngspice not installed; skipping");
        return;
    };
    let cfg = InterweaveConfig {
        min_benefit_pct: ANY_SAVING,
        ..InterweaveConfig::default()
    };
    let g = group_of(
        &[entry("circuits-hw", HW_ORG), entry("circuits-hw", HW_ENT)],
        &cfg,
    );
    let cancel = AtomicBool::new(false);
    let out = evaluate(&g, &ctx(&cfg, Mode::Run, Some(&spice), &cancel));
    let ev = &out.evaluation;
    eprintln!(
        "{}",
        serde_json::to_string_pretty(&evaluation_brief(ev)).unwrap()
    );
    if let Some(b) = &ev.benefit {
        eprintln!(
            "benefit: separate {:?} combined parts {} area {} cost {} power {}",
            b.separate_total,
            b.combined.parts,
            b.combined.area_mm2,
            b.combined.cost_gbp,
            b.combined.power_mw
        );
    }
    if let Some(v) = &ev.verification {
        eprintln!("{}", serde_json::to_string_pretty(&v.members).unwrap());
        eprintln!("simulated {} s, wall {} s", v.simulated_s_total, v.wall_s);
    }
    assert_eq!(ev.verdict, Verdict::Merged, "{:#?}", ev.reasons);
    let v = ev.verification.as_ref().unwrap();
    assert!(v.members.iter().all(|m| m.captured));
    assert!(v.worst_crosstalk <= cfg.crosstalk_max);
}
