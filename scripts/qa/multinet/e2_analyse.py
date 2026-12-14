#!/usr/bin/env python3
"""e2_analyse.py RUN_DIR: autoscale timeline of an E2 run (actions, placement,
node joins and leaves, depth changes, final metric counters)."""
import json, re, sys

d = sys.argv[1]
print("== actions (orchestrator log order)")
seen = {}
for line in open(f"{d}/orch.log", errors="replace"):
    m = re.search(r"\[autoscale\] action=(\S+) network=(\S+) node=(\S+) reason=(.*)", line)
    if m:
        a, n, node, why = m.groups()
        key = (a, n, node)
        seen[key] = seen.get(key, 0) + 1
        if seen[key] <= 2:
            print(f"  {a:14s} {n:10s} {node:22s} {why[:150]}")
for k, v in seen.items():
    if v > 2:
        print("  (repeated)", k, v, "times")
for pat in ("holding AARNN depth", "paused at step", "no longer reports", "Lowering AARNN depth", "depth reduced", "joined", "drain"):
    c = sum(1 for l in open(f"{d}/orch.log", errors="replace") if pat in l)
    if c:
        print(f"  orch log lines with '{pat}': {c}")
print("== placement, nodes and depth over time (sample.jsonl)")
t0, prev_nodes, prev_place, prev_depth = None, None, {}, {}
for line in open(f"{d}/sample.jsonl"):
    try:
        s = json.loads(line)
    except ValueError:
        continue
    t = s.get("t")
    if t is None:
        continue
    t0 = t0 or t
    rel = (t - t0) / 1000
    nodes = sorted(n["node"] for n in s.get("nodes", []))
    if nodes != prev_nodes:
        print(f"  {rel:7.1f}s nodes {nodes}")
        prev_nodes = nodes
    for node in s.get("nodes", []):
        for n in node.get("networks", []):
            nid = n["network"]
            if prev_place.get(nid) != node["node"]:
                print(f"  {rel:7.1f}s {nid} on {node['node']} at step {n['steps']} (was {prev_place.get(nid)})")
                prev_place[nid] = node["node"]
            dep = (n.get("depth"), n.get("depth_reductions"), n.get("depth_holds"))
            if prev_depth.get(nid, (None, None, None))[:2] != dep[:2]:
                print(f"  {rel:7.1f}s {nid} depth {dep[0]} reductions {dep[1]} holds {dep[2]}")
            prev_depth[nid] = dep
print(f"  last sample at {rel:.1f}s; final depth/reductions/holds:", prev_depth)
print("== final metrics")
last = []
try:
    block = []
    for line in open(f"{d}/metrics.txt", errors="replace"):
        if line.startswith("## "):
            if any(l.startswith("aarnn_autoscale") for l in block):
                last = block
            block = []
        else:
            block.append(line.rstrip())
    if any(l.startswith("aarnn_autoscale") for l in block):
        last = block
except FileNotFoundError:
    pass
for l in last:
    if l and not l.startswith("#"):
        print("  " + l)
