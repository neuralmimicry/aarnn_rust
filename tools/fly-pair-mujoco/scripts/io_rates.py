# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
"""Sensory afferent and MN firing rates by organ / motor group of a fly_pair_brains run.

io_rates.py RUN_DIR LABELS_DIR
"""
import json, sys, collections
run, lab = sys.argv[1], sys.argv[2]

def mn_group(label):
    t = label.split(':')[1].lower()
    if 'dlm' in t or 'dvm' in t: return 'wing_power'
    if 'tergotr' in t or t == 'ttmn' or t.startswith('sttm'): return 'jump_ttm'
    if t.startswith(('b1', 'b2', 'b3', 'i1', 'i2', 'iii', 'hg', 'ps1', 'tp')) or 'pleural' in t: return 'wing_steer_tension'
    if 'effabg' in t or 'mnad' in t: return 'abdomen'
    if 'cvn' in t or 'neck' in t: return 'neck'
    if any(k in t for k in ('flexor', 'extensor', 'reductor', 'depressor', 'levator', 'ltm', 'tendon', 'rotator', 'promotor', 'remotor', 'sternotr', 'adductor', 'abductor')): return 'leg'
    if t.startswith('mn') or any(k in t for k in ('pharyn', 'rostr', 'labell', 'haust', 'cibar')): return 'proboscis'
    return 'other'

out = {}
for fly in ('female', 'male'):
    labels = json.load(open(f'{lab}/{fly}_labels.json'))['connectome_labels']
    sens = labels['sensory_nodes']; outs = labels['output_nodes']
    counts = [0] * len(sens); frames = 0
    with open(f'{run}/{fly}_sensors.jsonl') as fh:
        next(fh)
        for line in fh:
            r = json.loads(line); frames += 1
            if 'sensors' in r:  # fly-pair-sensors-v1: dense
                for i, v in enumerate(r['sensors']):
                    if v: counts[i] += 1
            else:  # v2: the inputs that fired (graded levels are not counted as spikes)
                for i in r['spikes']:
                    counts[i] += 1
    secs = frames * 0.002
    org = collections.defaultdict(lambda: [0, 0])
    for name, c in zip(sens, counts):
        k = name.split('_')[2] if name.startswith('dros_s_') else name
        org[k][0] += 1; org[k][1] += c
    mn = [0] * len(outs)
    with open(f'{run}/{fly}_mn_spikes.jsonl') as fh:
        for line in fh:
            for o in json.loads(line)['mn']:
                mn[o] += 1
    grp = collections.defaultdict(lambda: [0, 0, 0])
    for name, c in zip(outs, mn):
        g = mn_group(name); grp[g][0] += 1; grp[g][1] += c; grp[g][2] += c > 0
    out[fly] = {
        'seconds': secs,
        'afferent_hz_by_organ (channels, mean Hz; 1 spike max per 2 ms frame)': {k: (v[0], round(v[1] / v[0] / secs, 1)) for k, v in sorted(org.items())},
        'mn_hz_by_group (MNs, mean Hz, active fraction)': {k: (v[0], round(v[1] / v[0] / secs, 2), round(v[2] / v[0], 2)) for k, v in sorted(grp.items())},
    }
print(json.dumps(out, indent=1))
