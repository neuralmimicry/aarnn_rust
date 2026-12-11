#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Write the Mg2+-block NMDA retune explicitly into tracked network configs.

    write_explicit_configs.py ROWS.jsonl [--dry-run]

ROWS.jsonl is the output of `examples/nmda_retune_configs` for the files to
patch (bare configs only; snapshots are left to the load-time conversion).
For each file without `aarnn_nmda_gate_model`, the converted ratios (rounded
to 4 decimals) replace `aarnn_bio.nmda_ratio` and every
`neuron_types[i].bio_params.nmda_ratio` (written also where the file
omitted it and relied on the 0.25 default), and
`"aarnn_nmda_gate_model": "mg_block"` is inserted after
`aarnn_nmda_voltage_sensitivity`. Nothing else changes; the file keeps its
indentation and key order (checked by a round trip before writing).
"""
import json
import sys

FIELD = "aarnn_nmda_gate_model"
DEFAULT_RATIO = 0.25  # AarnnBioParams::default().nmda_ratio


def layout(text):
    data = json.loads(text)
    for indent in (1, 2, 4):
        out = json.dumps(data, indent=indent, ensure_ascii=False)
        for tail in ("", "\n"):
            if out + tail == text:
                return indent, tail
    return None


def with_gate_field(cfg):
    out = {}
    for key, value in cfg.items():
        out[key] = value
        if key == "aarnn_nmda_voltage_sensitivity":
            out[FIELD] = "mg_block"
    if FIELD not in out:
        out[FIELD] = "mg_block"
    return out


def main():
    rows_path = sys.argv[1]
    dry = "--dry-run" in sys.argv
    changed = 0
    for line in open(rows_path):
        line = line.strip()
        if not line.startswith("{"):
            continue
        row = json.loads(line)
        path = row["file"]
        if row["snapshot"] or row["gate_field_present"]:
            print(f"skip {path} (snapshot={row['snapshot']}, gate={row['gate_field_present']})")
            continue
        text = open(path, encoding="utf-8").read()
        fmt = layout(text)
        if fmt is None:
            print(f"SKIP {path}: does not round-trip through json")
            continue
        cfg = json.loads(text)
        notes = []

        def set_ratio(bp, name, ratio):
            # An omitted nmda_ratio is the struct default (0.25), so the
            # converted value is written whenever it differs from that.
            new = round(ratio, 4)
            old = bp.get("nmda_ratio", DEFAULT_RATIO)
            if old != new or "nmda_ratio" in bp:
                if old != new:
                    notes.append(f"{name} {old}->{new}")
                bp["nmda_ratio"] = new

        if "aarnn_bio" in cfg or round(row["ratios"]["<default>"], 4) != DEFAULT_RATIO:
            bio = cfg.setdefault("aarnn_bio", {})
            set_ratio(bio, "<default>", row["ratios"]["<default>"])
        types = cfg.get("neuron_types") or []
        type_ratios = row["type_ratios"]
        if len(types) != len(type_ratios):
            print(f"SKIP {path}: {len(types)} types in file, {len(type_ratios)} decoded")
            continue
        for t, (name, ratio) in zip(types, type_ratios):
            assert t.get("name") == name, (path, t.get("name"), name)
            set_ratio(t.setdefault("bio_params", {}), name, ratio)
        cfg = with_gate_field(cfg)
        indent, tail = fmt
        out = json.dumps(cfg, indent=indent, ensure_ascii=False) + tail
        changed += 1
        uniq = sorted(set(n.split(" ", 1)[1] for n in notes))
        print(f"{path}: s={row['sensitivity']:.3f} {len(notes)} ratios {uniq}")
        if not dry:
            open(path, "w", encoding="utf-8").write(out)
    print(f"{changed} files {'would change' if dry else 'changed'}")


if __name__ == "__main__":
    main()
