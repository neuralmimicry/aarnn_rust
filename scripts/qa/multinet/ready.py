#!/usr/bin/env python3
"""ready.py SPEC [NODE...]: exit 0 when every network of SPEC is loaded on a node
(listed in that node's per-network resources); reads probe status JSON on stdin."""
import json, sys
spec = [s["network_id"] for s in json.load(open(sys.argv[1]))]
try:
    st = json.load(sys.stdin)
except Exception:
    sys.exit(2)
loaded = {n["network"] for node in st.get("nodes", []) for n in node.get("networks", [])}
nodes = {node["node"] for node in st.get("nodes", [])}
want_nodes = set(sys.argv[2:])
missing = [n for n in spec if n not in loaded]
print(f"loaded {len(spec) - len(missing)}/{len(spec)} nodes {sorted(nodes)}", file=sys.stderr)
# READY_MIN_PER_NODE=k: also wait until every wanted node runs k networks,
# so a measurement starts from an even placement.
import os
k = int(os.environ.get("READY_MIN_PER_NODE", "0") or 0)
per_node = {node["node"]: len(node.get("networks", [])) for node in st.get("nodes", [])}
short = [n for n in want_nodes if per_node.get(n, 0) < k]
# READY_UNIQUE=1: every network runs on exactly one node (no leftover copy).
if os.environ.get("READY_UNIQUE") == "1":
    hosts = {}
    for node in st.get("nodes", []):
        for net in node.get("networks", []):
            hosts.setdefault(net["network"], []).append(node["node"])
    short += [n for n in spec if len(hosts.get(n, [])) != 1]
sys.exit(0 if not missing and want_nodes <= nodes and not short else 1)
