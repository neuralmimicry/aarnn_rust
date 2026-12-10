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
sys.exit(0 if not missing and want_nodes <= nodes else 1)
