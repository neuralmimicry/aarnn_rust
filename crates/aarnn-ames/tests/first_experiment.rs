// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! First AMES experiment end to end at a small budget, plus the registry,
//! compiler, calibration and hardware-in-the-loop contracts.

use aarnn_ames::biological_reference::{CanonicalOptions, canonical};
use aarnn_ames::circuit_generator::{GeneratorOptions, Genome, generate};
use aarnn_ames::circuit_simulator::CircuitSimConfig;
use aarnn_ames::error::AmesError;
use aarnn_ames::experiment::{ExperimentConfig, run};
use aarnn_ames::fpaa_calibration::{Calibrator, HardwareCalibrator, SimulatedCalibrator};
use aarnn_ames::fpaa_resource_model::{An231e04, FpaaDevice};
use aarnn_ames::hardware_compiler::{
    An231e04Backend, HardwareBackend, SimulatedBackend, SupportLevel,
};
use aarnn_ames::hardware_in_loop::{HilTarget, PikaHil, SimulatedHil};
use aarnn_ames::phenotype_registry::Registry;
use aarnn_ames::resource_estimator::{EnergyModel, estimate};
use aarnn_ames::stimulus::{Split, SuiteSize, build_suite};
use aarnn_ames::util::CancelToken;

#[test]
fn first_experiment_small_budget_end_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ExperimentConfig::small(dir.path().join("out"));
    cfg.registry = Some(dir.path().join("registry"));
    cfg.threads = 2;
    let rep = run(&cfg, &CancelToken::new(), |m| eprintln!("{m}")).unwrap();
    assert_eq!(rep.hardware_status, "SIMULATED");
    assert_ne!(rep.train_suite_hash, rep.heldout_suite_hash);
    let keys: Vec<&str> = rep.variants.iter().map(|v| v.key.as_str()).collect();
    for k in ["a", "b", "c", "d-bio", "d-func"] {
        assert!(keys.contains(&k), "missing variant {k}: {keys:?}");
    }
    for v in &rep.variants {
        // Separate verdicts, both on the held-out split.
        assert_eq!(v.heldout.biological.split, Split::HeldOut);
        assert_eq!(v.heldout.functional.split, Split::HeldOut);
        assert_eq!(v.heldout.biological.suite_hash, rep.heldout_suite_hash);
        if v.key != "a" {
            assert!(v.simulated_hardware);
            assert!(v.resources.is_some());
            assert!(v.phenotype_id.is_some());
            assert_eq!(v.compiler_support, Some(SupportLevel::NeedsVendorTool));
        }
        // Functional equivalence never implies the biological verdict.
        if v.heldout.biological.pass {
            assert!(v.heldout.functional.pass);
        }
    }
    // The full structure as an ideal circuit reproduces the reference.
    let b = rep.variants.iter().find(|v| v.key == "b").unwrap();
    assert!(b.ideal_structure.as_ref().unwrap().biological.pass);
    // GNAT ran inside the neuron and its candidates were verified.
    let g = rep.gnat.as_ref().expect("GNAT analysis");
    assert!(!g.candidates.is_empty());
    assert_eq!(rep.gnat_verdicts.len(), g.candidates.len());
    assert!(rep.capacity.statement[0].contains("SIMULATED"));
    let md = std::fs::read_to_string(cfg.out_dir.join("summary.md")).unwrap();
    assert!(md.contains("SIMULATED"));
    // Registry: every phenotype verifies; tampering is detected.
    let reg = Registry::open(dir.path().join("registry")).unwrap();
    let all = reg.verify_all().unwrap();
    assert!(all.len() >= 4 && all.iter().all(|x| x.1));
    let id = &all[0].0;
    let p = dir
        .path()
        .join("registry/records")
        .join(format!("{id}.json"));
    let txt = std::fs::read_to_string(&p).unwrap();
    std::fs::write(&p, txt.replacen("\"seed\": 1", "\"seed\": 2", 1)).unwrap();
    assert!(reg.get(id).is_err());
    // Re-running resumes both searches from their checkpoints.
    let again = run(&cfg, &CancelToken::new(), |_| {}).unwrap();
    assert!(
        again
            .searches
            .iter()
            .all(|s| s.history.len() == rep.searches[0].history.len())
    );
}

#[test]
fn compiler_calibration_and_hil_contracts() {
    let r = canonical(&CanonicalOptions::default()).unwrap();
    let dev = An231e04::default();
    let c = generate(
        &r,
        &Genome::all_analogue(&r.spec),
        &GeneratorOptions::default(),
        Some(dev.model()),
        "b",
    )
    .unwrap();
    let est = estimate(&c, &dev, &EnergyModel::default(), 64);
    let art = An231e04Backend::default().compile(&c, &est).unwrap();
    assert_eq!(art.support, SupportLevel::NeedsVendorTool);
    assert_eq!(art.files.len() as u32, est.chips);
    assert!(
        art.manual_steps
            .iter()
            .any(|s| s.contains("AnadigmDesigner2"))
    );
    match An231e04Backend::default().bitstream(&art) {
        Err(AmesError::NeedsVendorTool { steps, .. }) => assert!(!steps.is_empty()),
        other => panic!("expected NeedsVendorTool, got {other:?}"),
    }
    let sim = SimulatedBackend.compile(&c, &est).unwrap();
    assert_eq!(sim.support, SupportLevel::Full);
    // Simulated HIL returns simulated traces; the Pi.Ka target is honest.
    let mut hil = SimulatedHil::new(CircuitSimConfig::switched_capacitor(dev.model().clone(), 3));
    assert!(hil.info().simulated);
    hil.program(&sim, &c).unwrap();
    let suite = build_suite(&r.spec, Split::HeldOut, SuiteSize::Small, 1).unwrap();
    let tr = hil.run(&r.spec, &suite.stimuli[0]).unwrap();
    assert!(!tr.soma_v.is_empty());
    let mut pika = PikaHil {
        host: "pika-host".into(),
    };
    assert!(pika.program(&art, &c).is_err());
    assert!(matches!(
        pika.run(&r.spec, &suite.stimuli[0]),
        Err(AmesError::NotYetSupported { .. })
    ));
    // Calibration: simulated offset trims; hardware is a scaffold.
    let cal = SimulatedCalibrator {
        sim: CircuitSimConfig::switched_capacitor(dev.model().clone(), 3),
    }
    .calibrate(&c, &r.spec)
    .unwrap();
    assert!(cal.simulated && !cal.params.is_empty());
    assert!(
        HardwareCalibrator {
            board: "pika".into()
        }
        .calibrate(&c, &r.spec)
        .is_err()
    );
}

/// The canonical neuron's slow stages (350 ms plateau, 120 ms calcium,
/// 200 ms threshold adaptation) need CAB clocks below the datasheet's
/// 1 kHz floor at real time. The Pi.Ka's measured floor (250 Hz on crowpi2
/// on 7 Dec 2026, 62.7 Hz since 9 Dec) removes those clock violations;
/// nothing else changes.
#[test]
fn measured_clock_floor_fits_the_slow_stages_in_real_time() {
    let r = canonical(&CanonicalOptions::default()).unwrap();
    let violations = |dev: &An231e04| -> Vec<String> {
        generate(
            &r,
            &Genome::all_analogue(&r.spec),
            &GeneratorOptions::default(),
            Some(dev.model()),
            "b",
        )
        .unwrap()
        .constraints
        .into_iter()
        .filter(|c| c.kind == "clock-violation")
        .map(|c| c.detail)
        .collect()
    };
    let datasheet = violations(&An231e04::default());
    let measured = violations(&An231e04::pika_measured());
    eprintln!("datasheet: {datasheet:#?}\nmeasured: {measured:#?}");
    assert!(
        !datasheet.is_empty(),
        "the 1 kHz floor should be too fast for a 350 ms stage"
    );
    assert!(measured.len() < datasheet.len(), "{measured:?}");
}

/// `--device pika-measured` must reach every variant and search: the
/// experiment used to build the datasheet device whatever the CLI said.
#[test]
fn experiment_runs_on_the_selected_device() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = ExperimentConfig::small(dir.path().join("out"));
    assert_eq!(cfg.device().model().cab_clock_min_hz, 1.0e3);
    cfg.pika_measured_device = true;
    cfg.functional_search = false;
    cfg.threads = 2;
    let rep = run(&cfg, &CancelToken::new(), |_| {}).unwrap();
    let measured = An231e04::pika_measured();
    assert_eq!(rep.capacity.device, measured.model().name);
}
