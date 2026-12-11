#!/usr/bin/env python3
"""e1_brief.py ANALYSIS.json: one line per run with the E1 pass metrics."""
import json, sys

d = json.load(open(sys.argv[1]))
b = d.get("baseline_summary", {})
print("baseline", b.get("run"), "A p50/p95 ms %.1f/%.1f" % (b.get("a_compute_ms_p50") or 0, b.get("a_compute_ms_p95") or 0),
      "rss", b.get("worker_rss_mb_max"))
for r in d["runs"]:
    v = r.get("vs_baseline") or {}
    w = v.get("hidden_block_means_welch") or {}
    ra, rb = v.get("step_rate_a") or {}, v.get("step_rate_b") or {}
    pct = w.get("ci95_pct_of_a") or [float("nan")] * 2
    print(r["run"], "common", v.get("common_steps"), "hid_id", v.get("identical_hidden_digest_steps"),
          "sens_id", v.get("identical_sensory_digest_steps"), "in_id", v.get("identical_input_frame_steps"),
          "first_div", v.get("first_divergent_digest_step"),
          "welch%% [%.1f,%.1f] blocks %s" % (pct[0], pct[1], w.get("blocks_b")),
          "rate med alone/co %.1f/%.1f p05 co %.1f stall alone/co %s/%s" % (ra.get("median") or 0, rb.get("median") or 0, rb.get("p05") or 0, ra.get("max_stall_ms"), rb.get("max_stall_ms")),
          "A p50/p95 %.1f/%.1f" % (r.get("a_compute_ms_p50") or 0, r.get("a_compute_ms_p95") or 0),
          "per_net", {k: round(x, 1) for k, x in (r.get("per_network_compute_ms_p50") or {}).items()},
          "rss", r.get("worker_rss_mb_max"), "pids", r.get("worker_pids"), "panic_contained", r.get("panic_contained"),
          "fatal", r.get("worker_fatal_exit"), "b_recovery", r.get("b_recovery"),
          "windows", [(p.get("event"), p.get("a_steps"), p.get("a_max_stall_ms")) for p in r.get("perturbation_windows", [])])
