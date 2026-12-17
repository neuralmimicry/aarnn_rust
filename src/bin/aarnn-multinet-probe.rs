// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Evidence probe for one distributed AARNN engine hosting several networks.
//!
//! ```text
//! aarnn-multinet-probe status  --orch URL
//! aarnn-multinet-probe record  --orch URL --network ID --out FILE --seconds S [--poll-ms 25]
//! aarnn-multinet-probe compare A.jsonl B.jsonl [--from STEP] [--to STEP]
//! aarnn-multinet-probe inject  --orch URL --network ID --seconds S [--hz 200] [--permille 100] [--seed 1]
//! aarnn-multinet-probe sample  --orch URL --out FILE --seconds S [--every-ms 1000]
//! aarnn-multinet-probe rates   SAMPLE.jsonl [--from-s 30] [--to-s S]
//! ```
//!
//! `record` follows the network's owner node and writes one JSON line per
//! simulation step with its output and sensory spike indices and the
//! worker's per-step digests of hidden, output and sensory activity, plus
//! timing lines (`{"t": wall ms, "s": step}`). `compare` reports whether two
//! recordings of the same network are identical step by step. `inject` sends
//! seeded sensory frames through the orchestrator's trusted gateway
//! (`NM_ORCHESTRATOR_BEARER_TOKEN`). `sample` writes the cluster status
//! (placement, per-network compute and depth, node memory, capacity policy
//! events) as JSON lines.

use aarnn_rust::distributed::proto::{
    NetworkActivityRequest, SensoryInputFrame, StatusRequest, StatusResponse,
    distributed_neuromorphic_client::DistributedNeuromorphicClient,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tonic::transport::Channel;

type Client = DistributedNeuromorphicClient<Channel>;

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn arg_or<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> T {
    arg(args, name)
        .and_then(|v| v.parse::<T>().ok())
        .unwrap_or(default)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn url(addr: &str) -> String {
    if addr.starts_with("http://") || addr.starts_with("https://") {
        addr.to_owned()
    } else {
        format!("http://{addr}")
    }
}

async fn connect(addr: &str) -> Result<Client, String> {
    let channel = tonic::transport::Endpoint::from_shared(url(addr))
        .map_err(|e| e.to_string())?
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(20))
        .connect()
        .await
        .map_err(|e| format!("connect {addr}: {e}"))?;
    Ok(DistributedNeuromorphicClient::new(channel)
        .max_decoding_message_size(512 * 1024 * 1024)
        .max_encoding_message_size(64 * 1024 * 1024))
}

async fn status(client: &mut Client) -> Result<StatusResponse, String> {
    client
        .get_system_status(StatusRequest {})
        .await
        .map(|r| r.into_inner())
        .map_err(|e| e.to_string())
}

/// Node that owns the network's output stage (the node holding its last
/// layer, or the only active owner).
fn owner_of(status: &StatusResponse, network: &str) -> Option<(String, String)> {
    let net = status.networks.iter().find(|n| n.network_id == network)?;
    let last = net.num_layers.saturating_sub(1);
    let mut owners: Vec<(&String, &aarnn_rust::distributed::proto::LayerRange)> = net
        .distribution
        .iter()
        .filter(|(_, r)| !r.layers.is_empty())
        .collect();
    owners.sort_by_key(|(id, r)| (!r.layers.contains(&last), (*id).clone()));
    let (node_id, _) = owners.first()?;
    let node = status.nodes.iter().find(|n| &n.node_id == *node_id)?;
    Some(((*node_id).clone(), node.address.clone()))
}

fn summarise(status: &StatusResponse) -> Value {
    let nodes: Vec<Value> = status
        .nodes
        .iter()
        .map(|n| {
            let r = n.resources.clone().unwrap_or_default();
            let mut nets: Vec<Value> = n
                .network_resources
                .iter()
                .map(|(id, m)| {
                    json!({
                        "network": id, "compute_ms": m.compute_ms, "avg_step_ms": m.avg_step_time_ms,
                        "depth": m.current_aarnn_depth, "desired_depth": m.desired_aarnn_depth,
                        "steps": m.steps, "compute_ms_total": m.compute_ms_total,
                        "depth_reductions": m.depth_reductions, "depth_holds": m.depth_holds,
                        "playing": m.playing, "neurons": m.num_neurons,
                    })
                })
                .collect();
            nets.sort_by(|a, b| a["network"].as_str().cmp(&b["network"].as_str()));
            json!({
                "node": n.node_id, "address": n.address, "cpu": r.cpu_usage,
                "rss": r.process_rss_bytes, "rss_peak": r.process_rss_peak_bytes,
                "mem_limit": r.memory_limit_bytes, "mem_headroom": r.memory_headroom_bytes,
                "capacity": r.capacity_score, "load1": r.load1, "threads": r.threads,
                "networks": nets,
            })
        })
        .collect();
    let networks: Vec<Value> = status
        .networks
        .iter()
        .map(|n| {
            let mut dist: BTreeMap<String, Value> = BTreeMap::new();
            for (node, r) in &n.distribution {
                dist.insert(
                    node.clone(),
                    json!({"layers": r.layers, "backup": r.backup_layers}),
                );
            }
            json!({
                "network": n.network_id, "layers": n.num_layers, "neurons": n.total_neurons,
                "playing": n.playing, "desired_depth": n.desired_aarnn_depth, "distribution": dist,
            })
        })
        .collect();
    let autoscale = status.autoscale.as_ref().map(|a| {
        json!({
            "enabled": a.enabled, "provider": a.provider, "nodes": a.nodes,
            "overloaded": a.overloaded_networks, "hold": a.depth_hold_networks,
            "pending": a.pending_tickets, "draining": a.draining_nodes,
            "provisioned": a.provisioned_nodes, "utilisation": a.cluster_utilisation,
            "scale_out": a.scale_out_requests, "scale_in": a.scale_in_releases,
            "migrations": a.migrations, "depth_permits": a.depth_reductions_permitted,
            "events": a.events.iter().map(|e| json!({
                "ts_ms": e.ts_ms, "action": e.action, "network": e.network_id,
                "node": e.node_id, "reason": e.reason})).collect::<Vec<_>>(),
        })
    });
    json!({"t": now_ms(), "nodes": nodes, "networks": networks, "autoscale": autoscale})
}

async fn cmd_status(args: &[String]) -> Result<(), String> {
    let orch = arg(args, "--orch").ok_or("--orch is required")?;
    let mut client = connect(&orch).await?;
    let s = status(&mut client).await?;
    println!(
        "{}",
        serde_json::to_string_pretty(&summarise(&s)).unwrap_or_default()
    );
    Ok(())
}

async fn cmd_sample(args: &[String]) -> Result<(), String> {
    let orch = arg(args, "--orch").ok_or("--orch is required")?;
    let out = arg(args, "--out").ok_or("--out is required")?;
    let seconds: f64 = arg_or(args, "--seconds", 60.0);
    let every = Duration::from_millis(arg_or(args, "--every-ms", 1000u64));
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&out)
        .map_err(|e| e.to_string())?;
    let mut client = connect(&orch).await?;
    let start = Instant::now();
    while start.elapsed().as_secs_f64() < seconds {
        match status(&mut client).await {
            Ok(s) => {
                writeln!(file, "{}", summarise(&s)).map_err(|e| e.to_string())?;
            }
            Err(e) => {
                writeln!(file, "{}", json!({"t": now_ms(), "error": e})).ok();
                if let Ok(c) = connect(&orch).await {
                    client = c;
                }
            }
        }
        tokio::time::sleep(every).await;
    }
    Ok(())
}

async fn cmd_record(args: &[String]) -> Result<(), String> {
    let orch = arg(args, "--orch").ok_or("--orch is required")?;
    let network = arg(args, "--network").ok_or("--network is required")?;
    let out = arg(args, "--out").ok_or("--out is required")?;
    let seconds: f64 = arg_or(args, "--seconds", 60.0);
    let max_steps: u64 = arg_or(args, "--max-steps", u64::MAX);
    let poll = Duration::from_millis(arg_or(args, "--poll-ms", 25u64));
    let mut file = std::io::BufWriter::new(std::fs::File::create(&out).map_err(|e| e.to_string())?);
    let mut orch_client = connect(&orch).await?;
    let mut owner: Option<(String, Client)> = None;
    let mut last_written: Option<u64> = None;
    let mut last_timing = Instant::now() - Duration::from_secs(10);
    let start = Instant::now();
    let mut gaps = 0u64;
    let mut written = 0u64;
    while start.elapsed().as_secs_f64() < seconds {
        if owner.is_none() {
            let s = status(&mut orch_client).await?;
            if let Some((node_id, addr)) = owner_of(&s, &network) {
                match connect(&addr).await {
                    Ok(c) => {
                        writeln!(file, "{}", json!({"t": now_ms(), "owner": node_id})).ok();
                        owner = Some((node_id, c));
                    }
                    Err(e) => eprintln!("[probe] {e}"),
                }
            }
            if owner.is_none() {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            }
        }
        let (node_id, client) = owner.as_mut().expect("owner");
        let response = client
            .get_network_activity(NetworkActivityRequest {
                network_id: network.clone(),
            })
            .await;
        let r = match response {
            Ok(r) => r.into_inner(),
            Err(e) => {
                writeln!(
                    file,
                    "{}",
                    json!({"t": now_ms(), "owner_lost": node_id.clone(), "error": e.message()})
                )
                .ok();
                owner = None;
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue;
            }
        };
        if !r.output_stage_assigned {
            owner = None;
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        let step = r.sim_step;
        if last_timing.elapsed() >= Duration::from_millis(250) {
            last_timing = Instant::now();
            let depth = r.neuromod.as_ref().map(|n| n.depth).unwrap_or(0);
            writeln!(
                file,
                "{}",
                json!({"t": now_ms(), "s": step, "node": node_id.clone(), "depth": depth})
            )
            .ok();
        }
        let digests: HashMap<u64, &aarnn_rust::distributed::proto::StepActivityDigest> =
            r.step_digests.iter().map(|d| (d.step, d)).collect();
        let covered = r
            .output_history
            .len()
            .min(r.sensory_history.len().max(r.output_history.len()));
        let oldest = step.saturating_sub(covered.saturating_sub(1) as u64);
        let from = match last_written {
            Some(prev) if prev >= step => {
                tokio::time::sleep(poll).await;
                continue;
            }
            Some(prev) => {
                if prev + 1 < oldest {
                    gaps += 1;
                    writeln!(file, "{}", json!({"gap": [prev + 1, oldest - 1]})).ok();
                }
                (prev + 1).max(oldest)
            }
            None => oldest,
        };
        for s in from..=step {
            let offset = (step - s) as usize;
            let o = r
                .output_history
                .get(offset)
                .map(|f| f.indices.clone())
                .unwrap_or_default();
            let i = r
                .sensory_history
                .get(offset)
                .map(|f| f.indices.clone())
                .unwrap_or_default();
            let mut line = json!({"s": s, "o": o, "i": i});
            if let Some(d) = digests.get(&s) {
                line["hd"] = json!(format!("{:016x}", d.hidden_digest));
                line["od"] = json!(format!("{:016x}", d.output_digest));
                line["sd"] = json!(format!("{:016x}", d.sensory_digest));
                line["id"] = json!(format!("{:016x}", d.input_digest));
                line["hc"] = json!(d.hidden_spike_counts);
                line["d"] = json!(d.aarnn_depth);
            }
            writeln!(file, "{line}").map_err(|e| e.to_string())?;
            written += 1;
        }
        last_written = Some(step);
        if written >= max_steps {
            break;
        }
        tokio::time::sleep(poll).await;
    }
    file.flush().ok();
    eprintln!(
        "[probe] {network}: {written} steps written, {gaps} gap(s), last step {last_written:?}"
    );
    Ok(())
}

#[derive(Default, Clone)]
struct StepRec {
    o: Vec<u64>,
    i: Vec<u64>,
    hd: Option<String>,
    od: Option<String>,
    sd: Option<String>,
    id: Option<String>,
    hc: Option<Vec<u64>>,
    d: Option<u64>,
}

fn load(path: &str) -> Result<(BTreeMap<u64, StepRec>, Vec<(u64, u64)>), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let mut steps = BTreeMap::new();
    let mut timing = Vec::new();
    for line in std::io::BufReader::new(file).lines() {
        let line = line.map_err(|e| e.to_string())?;
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let (Some(t), Some(s)) = (
            v.get("t").and_then(Value::as_u64),
            v.get("s").and_then(Value::as_u64),
        ) {
            timing.push((t, s));
            continue;
        }
        let Some(s) = v.get("s").and_then(Value::as_u64) else {
            continue;
        };
        let ints = |k: &str| -> Vec<u64> {
            v.get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_u64).collect())
                .unwrap_or_default()
        };
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        steps.insert(
            s,
            StepRec {
                o: ints("o"),
                i: ints("i"),
                hd: text("hd"),
                od: text("od"),
                sd: text("sd"),
                id: text("id"),
                hc: v.get("hc").map(|_| ints("hc")),
                d: v.get("d").and_then(Value::as_u64),
            },
        );
    }
    Ok((steps, timing))
}

/// Step rate (steps per wall second) between consecutive timing samples.
fn step_rates(timing: &[(u64, u64)]) -> Vec<f64> {
    timing
        .windows(2)
        .filter_map(|w| {
            let dt = w[1].0.saturating_sub(w[0].0) as f64 / 1000.0;
            let ds = w[1].1.saturating_sub(w[0].1) as f64;
            (dt > 0.05 && w[1].1 >= w[0].1).then_some(ds / dt)
        })
        .collect()
}

/// Longest wall time (ms) during which the step counter did not advance.
fn max_stall_ms(timing: &[(u64, u64)]) -> u64 {
    let mut longest = 0;
    let mut since: Option<(u64, u64)> = None;
    for &(t, s) in timing {
        match since {
            Some((t0, s0)) if s == s0 => longest = longest.max(t.saturating_sub(t0)),
            _ => since = Some((t, s)),
        }
    }
    longest
}

fn percentile(values: &[f64], q: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let rank = q * (sorted.len() - 1) as f64;
    let (lo, hi) = (rank.floor() as usize, rank.ceil() as usize);
    sorted[lo] + (sorted[hi] - sorted[lo]) * (rank - lo as f64)
}

/// Two-sided 95 % Student t quantile (Cornish-Fisher expansion; within
/// 0.01 of the table for df >= 4).
fn t975(df: f64) -> f64 {
    let z: f64 = 1.959_964;
    let z2 = z * z;
    let (z3, z5) = (z * z2, z * (z2 * z2));
    z + (z3 + z) / (4.0 * df) + (5.0 * z5 + 16.0 * z3 + 3.0 * z) / (96.0 * df * df)
}

/// Welch 95 % confidence interval of mean(b) - mean(a).
fn welch_ci(a: &[f64], b: &[f64]) -> Option<(f64, f64, f64)> {
    if a.len() < 2 || b.len() < 2 {
        return None;
    }
    let (ma, sa) = mean_sd(a);
    let (mb, sb) = mean_sd(b);
    let (va, vb) = (sa * sa / a.len() as f64, sb * sb / b.len() as f64);
    let se = (va + vb).sqrt();
    let df = if va + vb > 0.0 {
        (va + vb) * (va + vb) / (va * va / (a.len() - 1) as f64 + vb * vb / (b.len() - 1) as f64)
    } else {
        1e9
    };
    let diff = mb - ma;
    let half = t975(df.max(1.0)) * se;
    Some((diff, diff - half, diff + half))
}

fn mean_sd(v: &[f64]) -> (f64, f64) {
    if v.is_empty() {
        return (0.0, 0.0);
    }
    let m = v.iter().sum::<f64>() / v.len() as f64;
    let var = if v.len() > 1 {
        v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / (v.len() - 1) as f64
    } else {
        0.0
    };
    (m, var.sqrt())
}

fn cmd_compare(args: &[String]) -> Result<(), String> {
    let a = args.get(2).ok_or("two recordings are required")?;
    let b = args.get(3).ok_or("two recordings are required")?;
    let from: u64 = arg_or(args, "--from", 0);
    let to: u64 = arg_or(args, "--to", u64::MAX);
    let (sa, ta) = load(a)?;
    let (sb, tb) = load(b)?;
    let mut common = 0u64;
    let mut identical = 0u64;
    let mut digest_common = 0u64;
    let mut digest_identical = 0u64;
    let mut first_div: Option<u64> = None;
    let mut first_digest_div: Option<u64> = None;
    let mut output_spikes = 0u64;
    let mut input_spikes = 0u64;
    let mut hidden_spikes = 0u64;
    let mut hamming = 0u64;
    let mut depth_diff = 0u64;
    let mut same_hidden = 0u64;
    let mut same_output = 0u64;
    let mut same_sensory = 0u64;
    let mut same_input = 0u64;
    // Mean hidden spike count per 100-step block, for the statistical test.
    let mut blocks_a: BTreeMap<u64, (f64, f64)> = BTreeMap::new();
    let mut blocks_b: BTreeMap<u64, (f64, f64)> = BTreeMap::new();
    for (s, ra) in sa.range(from..=to) {
        if let Some(h) = &ra.hc {
            let block = blocks_a.entry(s / 100).or_default();
            block.0 += h.iter().sum::<u64>() as f64;
            block.1 += 1.0;
        }
    }
    for (s, rb) in sb.range(from..=to) {
        if let Some(h) = &rb.hc {
            let block = blocks_b.entry(s / 100).or_default();
            block.0 += h.iter().sum::<u64>() as f64;
            block.1 += 1.0;
        }
    }
    let block_means = |blocks: &BTreeMap<u64, (f64, f64)>| -> Vec<f64> {
        blocks
            .values()
            .filter(|(_, n)| *n >= 50.0)
            .map(|(sum, n)| sum / n)
            .collect()
    };
    let (means_a, means_b) = (block_means(&blocks_a), block_means(&blocks_b));
    for (s, ra) in sa.range(from..=to) {
        let Some(rb) = sb.get(s) else { continue };
        common += 1;
        output_spikes += ra.o.len() as u64;
        input_spikes += ra.i.len() as u64;
        hidden_spikes += ra.hc.as_ref().map(|h| h.iter().sum()).unwrap_or(0);
        let same = ra.o == rb.o && ra.i == rb.i;
        if same {
            identical += 1;
        } else {
            first_div.get_or_insert(*s);
            let xa: std::collections::BTreeSet<_> = ra.o.iter().collect();
            let xb: std::collections::BTreeSet<_> = rb.o.iter().collect();
            hamming += xa.symmetric_difference(&xb).count() as u64;
        }
        if ra.hd.is_some() && rb.hd.is_some() {
            digest_common += 1;
            same_hidden += u64::from(ra.hd == rb.hd);
            same_output += u64::from(ra.od == rb.od);
            same_sensory += u64::from(ra.sd == rb.sd);
            same_input += u64::from(ra.id == rb.id);
            if ra.hd == rb.hd && ra.od == rb.od && ra.sd == rb.sd {
                digest_identical += 1;
            } else {
                first_digest_div.get_or_insert(*s);
            }
            if ra.d != rb.d {
                depth_diff += 1;
            }
        }
    }
    let (rates_a, rates_b) = (step_rates(&ta), step_rates(&tb));
    let (ra_m, ra_sd) = mean_sd(&rates_a);
    let (rb_m, rb_sd) = mean_sd(&rates_b);
    let (mean_a, _) = mean_sd(&means_a);
    let welch = welch_ci(&means_a, &means_b).map(|(diff, lo, hi)| {
        json!({"blocks_a": means_a.len(), "blocks_b": means_b.len(), "mean_a": mean_a,
               "diff_b_minus_a": diff, "ci95": [lo, hi],
               "ci95_pct_of_a": [100.0 * lo / mean_a.max(1e-9), 100.0 * hi / mean_a.max(1e-9)]})
    });
    let summary = json!({
        "a": a, "b": b,
        "steps_a": sa.len(), "steps_b": sb.len(),
        "common_steps": common,
        "identical_output_and_input_steps": identical,
        "first_divergent_step": first_div,
        "output_hamming_total": hamming,
        "common_digest_steps": digest_common,
        "identical_digest_steps": digest_identical,
        "first_divergent_digest_step": first_digest_div,
        "steps_with_different_depth": depth_diff,
        "output_spikes_in_common_steps": output_spikes,
        "input_spikes_in_common_steps": input_spikes,
        "hidden_spikes_in_common_steps": hidden_spikes,
        "bit_identical": common > 0 && identical == common && digest_identical == digest_common,
        "identical_hidden_digest_steps": same_hidden,
        "identical_output_digest_steps": same_output,
        "identical_sensory_digest_steps": same_sensory,
        "identical_input_frame_steps": same_input,
        "hidden_block_means_welch": welch,
        "step_rate_a": {"mean": ra_m, "sd": ra_sd, "median": percentile(&rates_a, 0.5), "p05": percentile(&rates_a, 0.05), "samples": ta.len(), "max_stall_ms": max_stall_ms(&ta)},
        "step_rate_b": {"mean": rb_m, "sd": rb_sd, "median": percentile(&rates_b, 0.5), "p05": percentile(&rates_b, 0.05), "samples": tb.len(), "max_stall_ms": max_stall_ms(&tb)},
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&summary).unwrap_or_default()
    );
    Ok(())
}

fn sensory_width(status: &StatusResponse, network: &str) -> Option<usize> {
    let net = status.networks.iter().find(|n| n.network_id == network)?;
    let v: Value = serde_json::from_str(&net.config_json).ok()?;
    v.get("num_sensory_neurons")
        .or_else(|| v.get("net").and_then(|n| n.get("num_sensory_neurons")))
        .and_then(Value::as_u64)
        .map(|w| w as usize)
}

async fn cmd_inject(args: &[String]) -> Result<(), String> {
    let orch = arg(args, "--orch").ok_or("--orch is required")?;
    let network = arg(args, "--network").ok_or("--network is required")?;
    let seconds: f64 = arg_or(args, "--seconds", 30.0);
    let hz: f64 = arg_or(args, "--hz", 200.0);
    let permille: u64 = arg_or(args, "--permille", 100);
    let seed: u64 = arg_or(args, "--seed", 1);
    let token = std::env::var("NM_ORCHESTRATOR_BEARER_TOKEN")
        .map_err(|_| "NM_ORCHESTRATOR_BEARER_TOKEN is required")?;
    let mut client = connect(&orch).await?;
    let width = sensory_width(&status(&mut client).await?, &network)
        .filter(|w| *w > 0)
        .ok_or("cannot read the network's sensory width")?;
    let mut rng = fastrand::Rng::with_seed(seed);
    let period = Duration::from_secs_f64(1.0 / hz.max(1.0));
    let start = Instant::now();
    let session = format!("probe-{seed}");
    let (mut sent, mut refused) = (0u64, 0u64);
    let mut sequence = 0u64;
    while start.elapsed().as_secs_f64() < seconds {
        sequence += 1;
        let indices: Vec<u32> = (0..width as u32)
            .filter(|_| rng.u64(..1000) < permille)
            .collect();
        let mut request = tonic::Request::new(SensoryInputFrame {
            schema_version: 1,
            network_id: network.clone(),
            source_node_id: "multinet-probe".to_owned(),
            session_id: session.clone(),
            frame_sequence: sequence,
            step_index: sequence as i64,
            spikes: Vec::new(),
            active_spike_indices: indices,
            active_spike_indices_present: true,
        });
        request.metadata_mut().insert(
            "authorization",
            format!("Bearer {}", token.trim())
                .parse()
                .map_err(|_| "bad token")?,
        );
        match client.inject_external_sensory_frame(request).await {
            Ok(_) => sent += 1,
            Err(e) => {
                refused += 1;
                if refused <= 3 {
                    eprintln!("[probe] frame refused: {}", e.message());
                }
            }
        }
        tokio::time::sleep(period).await;
    }
    println!(
        "{}",
        json!({"network": network, "frames_sent": sent, "frames_refused": refused, "width": width, "hz": hz, "permille": permille, "seed": seed})
    );
    Ok(())
}

/// Step rates from a `sample` file over a window of seconds after the first
/// sample in which every network has stepped: per network (its own step
/// counter on whichever node runs it), aggregate, and per node.
fn cmd_rates(args: &[String]) -> Result<(), String> {
    let path = args.get(2).ok_or("a sample file is required")?;
    let from_s: f64 = arg_or(args, "--from-s", 30.0);
    let to_s: f64 = arg_or(args, "--to-s", f64::MAX);
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    // network -> [(t ms, steps, compute ms, node)]
    let mut series: BTreeMap<String, Vec<(u64, u64, f64, String)>> = BTreeMap::new();
    let mut start: Option<u64> = None;
    for line in std::io::BufReader::new(file).lines() {
        let Ok(v) = serde_json::from_str::<Value>(&line.map_err(|e| e.to_string())?) else {
            continue;
        };
        let Some(t) = v["t"].as_u64() else { continue };
        let Some(nodes) = v["nodes"].as_array() else {
            continue;
        };
        let mut seen: HashMap<String, (u64, f64, String)> = HashMap::new();
        for node in nodes {
            for net in node["networks"].as_array().into_iter().flatten() {
                let id = net["network"].as_str().unwrap_or_default().to_owned();
                let steps = net["steps"].as_u64().unwrap_or(0);
                let compute = net["compute_ms"].as_f64().unwrap_or(0.0);
                let host = node["node"].as_str().unwrap_or_default().to_owned();
                let entry = seen.entry(id).or_insert((0, 0.0, String::new()));
                if steps >= entry.0 {
                    *entry = (steps, compute, host);
                }
            }
        }
        let expected = v["networks"].as_array().map_or(0, Vec::len);
        if start.is_none() && expected > 0 && seen.len() >= expected {
            if seen.values().all(|(steps, _, _)| *steps > 0) {
                start = Some(t);
            }
        }
        for (id, (steps, compute, host)) in seen {
            series
                .entry(id)
                .or_default()
                .push((t, steps, compute, host));
        }
    }
    let start = start.ok_or("no sample in which every network has stepped")?;
    let lo = start + (from_s * 1000.0) as u64;
    let hi = start.saturating_add((to_s * 1000.0).min(1e15) as u64);
    let mut per_network = BTreeMap::new();
    let mut per_node: BTreeMap<String, f64> = BTreeMap::new();
    let mut aggregate = 0.0;
    let mut moved = 0usize;
    for (id, points) in &series {
        let window: Vec<_> = points
            .iter()
            .filter(|(t, ..)| *t >= lo && *t <= hi)
            .collect();
        let (Some(first), Some(last)) = (window.first(), window.last()) else {
            continue;
        };
        let dt = last.0.saturating_sub(first.0) as f64 / 1000.0;
        if dt <= 0.0 || last.1 < first.1 {
            continue;
        }
        let rate = (last.1 - first.1) as f64 / dt;
        let compute: Vec<f64> = window.iter().map(|p| p.2).collect();
        let (compute_mean, _) = mean_sd(&compute);
        if window.iter().any(|p| p.3 != first.3) {
            moved += 1;
        }
        aggregate += rate;
        *per_node.entry(last.3.clone()).or_default() += rate;
        per_network.insert(
            id.clone(),
            json!({"steps_per_s": rate, "step_ms": 1000.0 / rate.max(1e-9), "compute_ms": compute_mean, "node": last.3}),
        );
    }
    let rates: Vec<f64> = per_network
        .values()
        .filter_map(|v| v["steps_per_s"].as_f64())
        .collect();
    let (mean_rate, sd_rate) = mean_sd(&rates);
    println!(
        "{}",
        json!({
            "file": path, "from_s": from_s, "to_s": to_s, "networks": per_network.len(),
            "aggregate_steps_per_s": aggregate, "mean_network_steps_per_s": mean_rate,
            "sd_network_steps_per_s": sd_rate, "networks_that_moved": moved,
            "per_node_steps_per_s": per_node, "per_network": per_network,
        })
    );
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let result = match args.get(1).map(String::as_str) {
        Some("status") => runtime.block_on(cmd_status(&args)),
        Some("sample") => runtime.block_on(cmd_sample(&args)),
        Some("record") => runtime.block_on(cmd_record(&args)),
        Some("inject") => runtime.block_on(cmd_inject(&args)),
        Some("compare") => cmd_compare(&args),
        Some("rates") => cmd_rates(&args),
        _ => Err(
            "usage: aarnn-multinet-probe status|sample|record|inject|compare|rates ...".to_owned(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("[probe] {e}");
            ExitCode::FAILURE
        }
    }
}
