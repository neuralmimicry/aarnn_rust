// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Offline replay of a designed network file, for checking that growth and
//! synapse elimination keep the designed wiring.
//!
//! Loads a network file (for example
//! `configs/networks/nao_plus_body.network.json`) through the snapshot import
//! path, sets the layer depth and runs it for a simulated time, with no
//! input or with a synthesised sensory frame stream (by default 44 spikes per
//! 250 ms frame, the NAO+ Webots stream). `stream` spreads a frame's spikes
//! over the frame; `burst` puts them all on its first step, which with a
//! 250 ms frame always meets the 8 Hz thalamic gate at the same phase. Growth, morphology and plasticity
//! stay as configured; nothing drives the outputs (`aarnn_output_min_rate_hz`
//! is forced to 0).
//!
//! Every report interval it prints the non-zero synapses of every matrix
//! (against the file and against the network as imported), the morphology
//! contacts and how many of them sit on a pair without weight, the rate of
//! every hidden layer and of the outputs, and the homeostat set points. A
//! JSON summary with the pass bar follows at the end.
//!
//! Usage:
//!   cargo run --release --no-default-features --features parallel,growth3d,morpho \
//!     --example nao_replay -- --network nao_plus_body.network.json --depth 1 \
//!     --sim-ms 600000 --input stream --json out.json

#[cfg(all(feature = "growth3d", feature = "morpho"))]
fn main() -> Result<(), String> {
    replay::main()
}

#[cfg(not(all(feature = "growth3d", feature = "morpho")))]
fn main() {
    eprintln!("nao_replay needs --features growth3d,morpho");
    std::process::exit(2);
}

#[cfg(all(feature = "growth3d", feature = "morpho"))]
mod replay {
    use std::path::PathBuf;

    use aarnn_rust::config::{LIFParams, NetworkConfig, STDPParams};
    use aarnn_rust::runner::Runner;
    use aarnn_rust::sim::{Learning, NeuronModel};

    #[derive(Clone, Copy, PartialEq)]
    enum Input {
        None,
        /// Each channel fires at most once per frame, at a random step of the
        /// frame, as asynchronous afferents do.
        Stream,
        /// All of a frame's spikes on the frame's first step.
        Burst,
    }

    struct Args {
        network: PathBuf,
        depth: usize,
        sim_ms: f64,
        input: Input,
        frame_ms: f64,
        frame_spikes: f64,
        report_ms: f64,
        seed: u64,
        json: Option<PathBuf>,
        overrides: Vec<(String, serde_json::Value)>,
    }

    fn parse_args() -> Result<Args, String> {
        let mut a = Args {
            network: PathBuf::new(),
            depth: 1,
            sim_ms: 600_000.0,
            input: Input::Stream,
            frame_ms: 250.0,
            frame_spikes: 44.0,
            report_ms: 10_000.0,
            seed: 0x5eed,
            json: None,
            overrides: Vec::new(),
        };
        let mut network = None;
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
            let num = |s: String| s.parse::<f64>().map_err(|e| format!("{e}"));
            match arg.as_str() {
                "--network" => network = Some(PathBuf::from(value("--network")?)),
                "--depth" => {
                    a.depth = value("--depth")?.parse().map_err(|e| format!("{e}"))?;
                }
                "--sim-ms" => a.sim_ms = num(value("--sim-ms")?)?,
                "--input" => {
                    a.input = match value("--input")?.as_str() {
                        "none" => Input::None,
                        "stream" => Input::Stream,
                        "burst" => Input::Burst,
                        other => return Err(format!("--input none|stream|burst, not {other}")),
                    }
                }
                "--frame-ms" => a.frame_ms = num(value("--frame-ms")?)?,
                "--frame-spikes" => a.frame_spikes = num(value("--frame-spikes")?)?,
                "--report-ms" => a.report_ms = num(value("--report-ms")?)?,
                "--seed" => a.seed = value("--seed")?.parse().map_err(|e| format!("{e}"))?,
                "--json" => a.json = Some(PathBuf::from(value("--json")?)),
                "--set" => {
                    let kv = value("--set")?;
                    let (k, v) = kv
                        .split_once('=')
                        .ok_or_else(|| format!("--set key=json, not {kv}"))?;
                    let v = serde_json::from_str(v).map_err(|e| format!("--set {k}: {e}"))?;
                    a.overrides.push((k.to_string(), v));
                }
                "-h" | "--help" => {
                    println!(
                        "nao_replay --network FILE [--depth 1] [--sim-ms 600000] \
                         [--input none|stream|burst] [--frame-ms 250] [--frame-spikes 44] \
                         [--report-ms 10000] [--seed N] [--set key=json]... [--json OUT]"
                    );
                    std::process::exit(0);
                }
                other => return Err(format!("unknown argument {other}")),
            }
        }
        a.network = network.ok_or("--network is required")?;
        Ok(a)
    }

    /// SplitMix64: deterministic input without a dependency.
    struct SplitMix(u64);
    impl SplitMix {
        fn next_f64(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            (z >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// Non-zero synapses of each matrix.
    #[derive(Clone, Debug, Default, serde::Serialize)]
    struct Counts {
        w_in: usize,
        fwd: Vec<usize>,
        bwd: Vec<usize>,
        rec: Vec<usize>,
        w_out: usize,
    }

    impl Counts {
        fn total(&self) -> usize {
            self.w_in
                + self.fwd.iter().sum::<usize>()
                + self.bwd.iter().sum::<usize>()
                + self.rec.iter().sum::<usize>()
                + self.w_out
        }
    }

    /// A dense `{rows, cols, data}` matrix of the network file.
    struct FileMatrix {
        cols: usize,
        data: Vec<f64>,
    }

    impl FileMatrix {
        fn parse(v: &serde_json::Value) -> Option<Self> {
            let cols = v.get("cols")?.as_u64()? as usize;
            let data = v
                .get("data")?
                .as_array()?
                .iter()
                .map(|x| x.as_f64().unwrap_or(0.0))
                .collect();
            Some(Self { cols, data })
        }
        fn entries(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
            self.data
                .iter()
                .enumerate()
                .filter(|(_, w)| **w != 0.0)
                .map(|(k, _)| (k / self.cols.max(1), k % self.cols.max(1)))
        }
    }

    struct FileMatrices {
        w_in: Option<FileMatrix>,
        fwd: Vec<FileMatrix>,
        bwd: Vec<FileMatrix>,
        rec: Vec<FileMatrix>,
        w_out: Option<FileMatrix>,
    }

    impl FileMatrices {
        fn parse(v: &serde_json::Value) -> Self {
            let list = |k: &str| -> Vec<FileMatrix> {
                v.get(k)
                    .and_then(|x| x.as_array())
                    .map(|a| a.iter().filter_map(FileMatrix::parse).collect())
                    .unwrap_or_default()
            };
            Self {
                w_in: v.get("w_in").and_then(FileMatrix::parse),
                fwd: list("w_hh_fwd"),
                bwd: list("w_hh_bwd"),
                rec: list("w_hh_rec"),
                w_out: v.get("w_out").and_then(FileMatrix::parse),
            }
        }
        fn counts(&self) -> Counts {
            let n = |m: &FileMatrix| m.entries().count();
            Counts {
                w_in: self.w_in.as_ref().map_or(0, n),
                fwd: self.fwd.iter().map(n).collect(),
                bwd: self.bwd.iter().map(n).collect(),
                rec: self.rec.iter().map(n).collect(),
                w_out: self.w_out.as_ref().map_or(0, n),
            }
        }
    }

    fn dense_nnz(m: &ndarray::Array2<f64>) -> usize {
        m.iter().filter(|w| **w != 0.0).count()
    }

    fn sparse_nnz(m: &aarnn_rust::aarnn::sparse::SparseRows) -> usize {
        m.iter().filter(|(_, _, w)| *w != 0.0).count()
    }

    fn rec_weight(r: &Runner, l: usize, row: usize, col: usize) -> Option<f64> {
        match r.sparse_rec.get(l).and_then(Option::as_ref) {
            Some(sm) => sm.get(row, col),
            None => r.w_hh_rec.get(l).and_then(|m| m.get((row, col)).copied()),
        }
    }

    fn runner_counts(r: &Runner) -> Counts {
        Counts {
            w_in: r.sparse_in.as_ref().map_or(dense_nnz(&r.w_in), sparse_nnz),
            fwd: r.w_hh_fwd.iter().map(dense_nnz).collect(),
            bwd: r.w_hh_bwd.iter().map(dense_nnz).collect(),
            rec: (0..r.w_hh_rec.len().max(r.sparse_rec.len()))
                .map(|l| match r.sparse_rec.get(l).and_then(Option::as_ref) {
                    Some(sm) => sparse_nnz(sm),
                    None => r.w_hh_rec.get(l).map_or(0, dense_nnz),
                })
                .collect(),
            w_out: r
                .sparse_out
                .as_ref()
                .map_or(dense_nnz(&r.w_out), sparse_nnz),
        }
    }

    /// Designed synapses (file entries) still non-zero at the same cells.
    /// Growth appends cells, so the designed indices keep their cells.
    fn designed_kept(r: &Runner, f: &FileMatrices) -> Counts {
        let kept = |m: &FileMatrix, w: &dyn Fn(usize, usize) -> f64| {
            m.entries().filter(|&(i, j)| w(i, j) != 0.0).count()
        };
        Counts {
            w_in: f
                .w_in
                .as_ref()
                .map_or(0, |m| kept(m, &|i, j| r.in_weight(i, j))),
            fwd: f
                .fwd
                .iter()
                .enumerate()
                .map(|(l, m)| {
                    kept(m, &|i, j| {
                        r.w_hh_fwd
                            .get(l)
                            .and_then(|w| w.get((i, j)).copied())
                            .unwrap_or(0.0)
                    })
                })
                .collect(),
            bwd: f
                .bwd
                .iter()
                .enumerate()
                .map(|(l, m)| {
                    kept(m, &|i, j| {
                        r.w_hh_bwd
                            .get(l)
                            .and_then(|w| w.get((i, j)).copied())
                            .unwrap_or(0.0)
                    })
                })
                .collect(),
            rec: f
                .rec
                .iter()
                .enumerate()
                .map(|(l, m)| kept(m, &|i, j| rec_weight(r, l, i, j).unwrap_or(0.0)))
                .collect(),
            w_out: f
                .w_out
                .as_ref()
                .map_or(0, |m| kept(m, &|i, j| r.out_weight(i, j))),
        }
    }

    /// Weight of a morphology contact's pair (`None`: no matrix cell).
    fn pair_weight(
        r: &Runner,
        pre_l: isize,
        pre: usize,
        post_l: isize,
        post: usize,
    ) -> Option<f64> {
        let (in_l, out_l) = r.get_io_layers();
        let n = r.net.num_hidden_layers as isize;
        if pre_l == -1 {
            (post_l == in_l as isize).then(|| r.in_weight(post, pre))
        } else if post_l == n {
            (pre_l == out_l as isize).then(|| r.out_weight(post, pre))
        } else if post_l == pre_l + 1 {
            r.w_hh_fwd
                .get(pre_l as usize)
                .and_then(|w| w.get((post, pre)).copied())
        } else if pre_l == post_l + 1 {
            r.w_hh_bwd
                .get(post_l as usize)
                .and_then(|w| w.get((post, pre)).copied())
        } else if pre_l == post_l && pre_l >= 0 {
            rec_weight(r, pre_l as usize, post, pre)
        } else {
            None
        }
    }

    /// (contacts, contacts on a pair without weight, of them I/O contacts).
    fn contact_counts(r: &Runner) -> (usize, usize, usize) {
        let n = r.net.num_hidden_layers as isize;
        let mut silent = 0;
        let mut silent_io = 0;
        for s in &r.morph.synapses {
            let (pl, pi, ql, qi) = (s.pre_layer(), s.pre_id(), s.post_layer(), s.post_id());
            if pair_weight(r, pl, pi, ql, qi) == Some(0.0) {
                silent += 1;
                if pl == -1 || ql == n {
                    silent_io += 1;
                }
            }
        }
        (r.morph.synapses.len(), silent, silent_io)
    }

    fn median(mut v: Vec<f64>) -> Option<f64> {
        v.retain(|x| x.is_finite() && *x >= 0.0);
        if v.is_empty() {
            return None;
        }
        v.sort_by(|a, b| a.total_cmp(b));
        Some(v[v.len() / 2])
    }

    fn ratio(a: usize, b: usize) -> f64 {
        if b == 0 { 1.0 } else { a as f64 / b as f64 }
    }

    pub fn main() -> Result<(), String> {
        let args = parse_args()?;
        let raw = std::fs::read_to_string(&args.network)
            .map_err(|e| format!("read {}: {e}", args.network.display()))?;
        let mut file_json: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| format!("parse network file: {e}"))?;
        let file = FileMatrices::parse(&file_json);
        let file_counts = file.counts();
        // `--set` also applies to the file's network config before the
        // import, so that import-time settings (for example the topology
        // rewiring) take effect.
        let raw = match file_json.get_mut("net").and_then(|n| n.as_object_mut()) {
            Some(net) if !args.overrides.is_empty() => {
                for (k, val) in &args.overrides {
                    net.insert(k.clone(), val.clone());
                }
                serde_json::to_string(&file_json).map_err(|e| e.to_string())?
            }
            _ => raw,
        };
        drop(file_json);

        let mut r = Runner::new(
            LIFParams::default(),
            STDPParams::default(),
            NetworkConfig::default(),
            NeuronModel::Aarnn,
            Learning::Aarnn,
        );
        let t_load = std::time::Instant::now();
        r.import_network_json(&raw)
            .map_err(|e| format!("import failed: {e}"))?;
        drop(raw);
        r.net.aarnn_layer_depth = args.depth;
        r.net.aarnn_output_min_rate_hz = 0.0;
        if !args.overrides.is_empty() {
            let mut v = serde_json::to_value(&r.net).map_err(|e| e.to_string())?;
            let obj = v.as_object_mut().ok_or("net is not an object")?;
            for (k, val) in &args.overrides {
                if !obj.contains_key(k) {
                    return Err(format!("unknown net field {k}"));
                }
                obj.insert(k.clone(), val.clone());
            }
            r.net = serde_json::from_value(v).map_err(|e| e.to_string())?;
        }
        let import_counts = runner_counts(&r);
        let n_layers = r.net.num_hidden_layers;
        let n_sens = r.net.num_sensory_neurons;
        let dt = r.lif.dt.max(1.0e-6);
        let steps = (args.sim_ms / dt).round() as u64;
        let report_steps = ((args.report_ms / dt).round() as u64).max(1);
        let frame_steps = ((args.frame_ms / dt).round() as u64).max(1);
        eprintln!(
            "loaded {} in {:.1} s: {} sensory, layers {:?}, {} outputs, io layers {:?}, dt {} ms, \
             depth {}, growth {}, morphology growth {}, plasticity {}",
            args.network.display(),
            t_load.elapsed().as_secs_f64(),
            n_sens,
            (0..n_layers).map(|l| r.layer_size(l)).collect::<Vec<_>>(),
            r.net.num_output_neurons,
            r.get_io_layers(),
            dt,
            r.net.aarnn_layer_depth,
            r.net.growth_enabled,
            r.net.morpho_growth_enabled,
            r.net.aarnn_plasticity_enabled,
        );
        eprintln!(
            "synapses: file {} {:?}, imported {} {:?}",
            file_counts.total(),
            file_counts,
            import_counts.total(),
            import_counts
        );

        // Per-channel spike probability per frame: skewed (some channels
        // tonic, most quiet), summing to about `frame_spikes`.
        let mut rng = SplitMix(args.seed);
        let raw_w: Vec<f64> = (0..n_sens)
            .map(|_| -(1.0 - rng.next_f64()).max(1e-12).ln())
            .collect();
        let sum_w: f64 = raw_w.iter().sum::<f64>().max(1e-12);
        let p_frame: Vec<f64> = raw_w
            .iter()
            .map(|w| (args.frame_spikes * w / sum_w).clamp(0.0, 1.0))
            .collect();

        let mut window_spikes_h = vec![0u64; n_layers];
        let mut window_spikes_o = 0u64;
        let mut window_cell_steps_h = vec![0u64; n_layers];
        let mut total_spikes_o = 0u64;
        let mut total_spikes_s = 0u64;
        let mut reports = Vec::new();
        let t_run = std::time::Instant::now();
        let mut s = vec![0i8; n_sens];
        // Step at which each channel fires next (`u64::MAX`: not this frame).
        let mut due = vec![u64::MAX; n_sens];
        for step in 0..steps {
            s.iter_mut().for_each(|x| *x = 0);
            if args.input != Input::None && step % frame_steps == 0 {
                for (d, p) in due.iter_mut().zip(&p_frame) {
                    if rng.next_f64() < *p {
                        *d = if args.input == Input::Burst {
                            step
                        } else {
                            step + ((rng.next_f64() * frame_steps as f64) as u64)
                                .min(frame_steps - 1)
                        };
                    }
                }
            }
            if args.input != Input::None {
                for (x, d) in s.iter_mut().zip(due.iter_mut()) {
                    if *d == step {
                        *x = 1;
                        *d = u64::MAX;
                        total_spikes_s += 1;
                    }
                }
            }
            r.step(Some(&s));
            for l in 0..n_layers.min(r.last_spk_h.len()) {
                window_spikes_h[l] += r.last_spk_h[l].iter().filter(|v| **v != 0).count() as u64;
                window_cell_steps_h[l] += r.last_spk_h[l].len() as u64;
            }
            let o = r.last_spk_o.iter().filter(|v| **v != 0).count() as u64;
            window_spikes_o += o;
            total_spikes_o += o;
            if (step + 1) % report_steps == 0 || step + 1 == steps {
                let window_steps = (step % report_steps) + 1;
                let window_s = window_steps as f64 * dt / 1000.0;
                let rates_h: Vec<f64> = (0..n_layers)
                    .map(|l| {
                        let cells = window_cell_steps_h[l] as f64 / window_steps as f64;
                        if cells > 0.0 {
                            window_spikes_h[l] as f64 / cells / window_s
                        } else {
                            0.0
                        }
                    })
                    .collect();
                let n_out = r.last_spk_o.len().max(1) as f64;
                let rate_o = window_spikes_o as f64 / n_out / window_s;
                let set_points: Vec<Option<f64>> = (0..=n_layers)
                    .map(|p| {
                        r.rate_homeostat
                            .set_point_hz
                            .get(p)
                            .and_then(|v| median(v.clone()))
                    })
                    .collect();
                let counts = runner_counts(&r);
                let kept = designed_kept(&r, &file);
                let (contacts, silent, silent_io) = contact_counts(&r);
                // Snapshot of each layer's membrane and synaptic state at the
                // report step (means over the layer's cells), to tell a layer
                // without input from one whose input does not reach threshold.
                let layer_state: Vec<serde_json::Value> = (0..n_layers)
                    .map(|l| {
                        let n = r.layer_size(l);
                        let take = |v: Option<&ndarray::Array1<f64>>| {
                            v.map(|a| {
                                let k = n.min(a.len());
                                if k == 0 {
                                    0.0
                                } else {
                                    a.iter().take(k).sum::<f64>() / k as f64
                                }
                            })
                        };
                        serde_json::json!({
                            "v_mean": take(r.v_h.get(l)),
                            "v_max": r.v_h.get(l).map(|a| a.iter().take(n).cloned().fold(f64::MIN, f64::max)),
                            "ampa": take(r.syn_ampa_h.get(l)),
                            "nmda": take(r.syn_nmda_h.get(l)),
                            "gaba": take(r.syn_gaba_h.get(l)),
                            "stp_x": take(r.stp_x_h.get(l)),
                        })
                    })
                    .collect();
                let line = serde_json::json!({
                    "t_ms": r.t_ms,
                    "wall_s": t_run.elapsed().as_secs_f64(),
                    "layer_sizes": (0..n_layers).map(|l| r.layer_size(l)).collect::<Vec<_>>(),
                    "rate_hz": rates_h,
                    "output_rate_hz": rate_o,
                    "output_spikes_total": total_spikes_o,
                    "set_point_hz": set_points,
                    "synapses": counts.total(),
                    "synapses_by_matrix": counts,
                    "designed_kept": kept.total(),
                    "designed_kept_by_matrix": kept,
                    "contacts": contacts,
                    "contacts_without_weight": silent,
                    "io_contacts_without_weight": silent_io,
                    "layer_state": layer_state,
                });
                println!("{line}");
                reports.push(line);
                window_spikes_h.iter_mut().for_each(|x| *x = 0);
                window_cell_steps_h.iter_mut().for_each(|x| *x = 0);
                window_spikes_o = 0;
            }
        }

        let last = reports.last().cloned().unwrap_or_default();
        let kept_final = designed_kept(&r, &file);
        let counts_final = runner_counts(&r);
        let rates: Vec<f64> = last["rate_hz"]
            .as_array()
            .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
            .unwrap_or_default();
        let sets: Vec<Option<f64>> = last["set_point_hz"]
            .as_array()
            .map(|a| a.iter().map(|x| x.as_f64()).collect())
            .unwrap_or_default();
        let layer_ratio: Vec<Option<f64>> = rates
            .iter()
            .zip(&sets)
            .map(|(r, s)| s.filter(|s| *s > 0.0).map(|s| r / s))
            .collect();
        let (in_l, _) = r.get_io_layers();
        let rates_ok = layer_ratio
            .iter()
            .enumerate()
            .filter(|(l, _)| *l >= in_l)
            .all(|(_, x)| x.is_some_and(|x| (0.5..=2.0).contains(&x)));
        let summary = serde_json::json!({
            "network": args.network.display().to_string(),
            "depth": args.depth,
            "input": match args.input {
                Input::None => "none",
                Input::Stream => "stream",
                Input::Burst => "burst",
            },
            "sim_ms": args.sim_ms,
            "dt_ms": dt,
            "wall_s": t_run.elapsed().as_secs_f64(),
            "sensory_spikes": total_spikes_s,
            "synapses_file": file_counts.total(),
            "synapses_imported": import_counts.total(),
            "synapses_final": counts_final.total(),
            "file_by_matrix": file_counts,
            "imported_by_matrix": import_counts,
            "final_by_matrix": counts_final,
            "designed_kept": kept_final.total(),
            "designed_kept_by_matrix": kept_final,
            "kept_vs_file": ratio(kept_final.total(), file_counts.total()),
            "kept_vs_import": ratio(kept_final.total(), import_counts.total()),
            "layer_rate_over_set_point": layer_ratio,
            "output_spikes": total_spikes_o,
            "pass": {
                "designed_kept_95pct_of_import": ratio(kept_final.total(), import_counts.total()) >= 0.95,
                "designed_kept_95pct_of_file": ratio(kept_final.total(), file_counts.total()) >= 0.95,
                "rates_within_half_to_double_set_points_from_input_layer": rates_ok,
                "motor_spikes": total_spikes_o > 0,
            },
        });
        println!("SUMMARY {summary}");
        if let Some(path) = &args.json {
            let doc = serde_json::json!({ "summary": summary, "reports": reports });
            std::fs::write(
                path,
                serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?,
            )
            .map_err(|e| format!("write {}: {e}", path.display()))?;
        }
        Ok(())
    }
}
