#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Independent checks of scripts/build_celegans_network_json.py.

The source is re-parsed here with its own pattern (signed counts, comment
lines skipped) and every synapse is compared with the generated matrices:
exact signed counts, no extra or missing entries, the documented polarity
rule, anatomical typing, biologically matched sensory projections and the
electrical-synapse matrix. Run: python3 -m unittest scripts/qa/test_celegans_import.py
"""
import json
import re
import subprocess
import sys
import tempfile
import unittest
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / 'scripts'))
import celegans_anatomy as A  # noqa: E402

GABA = {f'DD{i}' for i in range(1, 7)} | {f'VD{i}' for i in range(1, 14)} | {'RMED', 'RMEV', 'RMEL', 'RMER', 'AVL', 'DVB', 'RIS'}


def source_pairs():
    pairs = defaultdict(int)
    current = None
    for line in (ROOT / 'celegans.py').read_text().splitlines():
        if line.strip().startswith('#'):
            continue
        m = re.match(r'^def\s+([A-Za-z0-9_]+)\s*\(', line)
        if m:
            current = m.group(1) if m.group(1).isupper() and not re.search(r'[a-z_]', m.group(1)) else None
            continue
        if current:
            for post, w in re.findall(r"postsynaptic\['([^']+)'\]\s*\+=\s*(-?\s*\d+)", line):
                pairs[(current, post)] += int(w.replace(' ', ''))
    return {k: v for k, v in pairs.items() if v != 0}


def h_idx(name, snap):
    return snap['connectome_labels']['hidden_nodes'].index(name)


class CelegansImport(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        out = Path(cls.tmp.name)
        builds = (('v2', []), ('source', ['--polarity', 'source']), ('legacy24', ['--no-proprioception']),
                  ('graded', ['--motor-model', 'graded', '--muscle-model', 'graded', '--b-plateau-mv', '30']),
                  ('bbc', ['--b-proprioception', 'stretch']),
                  ('forward', ['--motor-model', 'graded', '--muscle-model', 'graded', '--b-plateau-mv', '22',
                               '--graded-classes', 'AVA,AVB', '--tonic', 'AVB=2.5', '--tonic', 'AVA=-1']),
                  ('isolated', ['--b-proprioception', 'stretch', '--isolate', 'bbc']),
                  ('isolated_avb', ['--b-proprioception', 'stretch', '--isolate', 'bbc', '--isolate-add', 'AVB']),
                  ('bbc_full', ['--b-proprioception', 'stretch']),
                  ('minimal', ['--b-proprioception', 'stretch', '--isolate', 'bbc-minimal']),
                  ('anterior', ['--b-proprioception', 'stretch', '--b-field', '0', '--b-field-anterior', '0.5']),
                  ('nogap', ['--gap-junctions', 'none']))
        # The checks above this class were written against Busbice 2014
        # (celegans.py); they pin that source. The Cook 2019 builds (the
        # default) are checked against the edge list below.
        builds = tuple((n, ['--chemical-source', 'busbice'] + e) for n, e in builds)
        builds += (('cook', []), ('cook_source', ['--polarity', 'source']), ('cook24', ['--no-proprioception']))
        for name, extra in builds:
            subprocess.run([sys.executable, str(ROOT / 'scripts/build_celegans_network_json.py'), '--output', str(out / f'{name}.json'),
                            '--config-out', str(out / f'{name}.config.json')] + extra, cwd=ROOT, check=True, capture_output=True)
        cls.snap = {n: json.loads((out / f'{n}.json').read_text()) for n, _ in builds}
        cls.pairs = source_pairs()

    def dense(self, m):
        return [m['data'][r * m['cols']:(r + 1) * m['cols']] for r in range(m['rows'])]

    def signed_counts(self, snap):
        L = snap['connectome_labels']
        unit = L['weights']['unit_per_synapse']
        h = {n: i for i, n in enumerate(L['hidden_nodes'])}
        o = {n: i for i, n in enumerate(L['output_nodes'])}
        rec, out = self.dense(snap['w_hh_rec'][0]), self.dense(snap['w_out'])
        got = {}
        for post, i in h.items():
            for pre, j in h.items():
                if rec[i][j]:
                    got[(pre, post)] = rec[i][j] / unit
        for post, k in o.items():
            for pre, j in h.items():
                if out[k][j]:
                    got[(pre, post)] = out[k][j] / unit
        return got, L

    def test_every_source_synapse_imported_with_exact_signed_count(self):
        got, L = self.signed_counts(self.snap['source'])
        self.assertEqual(len(self.pairs), 3689)
        self.assertEqual(sum(1 for v in self.pairs.values() if v < 0), 125)
        self.assertEqual(set(got), set(self.pairs), 'missing or extra synapses')
        for k, v in self.pairs.items():
            self.assertAlmostEqual(got[k], v, places=9, msg=k)
        # Presence counts equal |count|; |w| never exceeds the STDP bound.
        self.assertLessEqual(max(abs(x) for m in (self.snap['source']['w_hh_rec'][0], self.snap['source']['w_out']) for x in m['data']), 1.0 + 1e-12)

    def test_transmitter_polarity_rule(self):
        got, L = self.signed_counts(self.snap['v2'])
        hidden = set(L['hidden_nodes'])
        self.assertEqual(set(got), set(self.pairs))
        for (pre, post), v in self.pairs.items():
            expected = -abs(v) if (post in hidden and pre in GABA) else v
            self.assertAlmostEqual(got[(pre, post)], expected, places=9, msg=(pre, post))
        self.assertEqual(sorted(L['polarity']['gabaergic_neurons']), sorted(GABA))

    def test_anatomy_types_are_correct(self):
        L = self.snap['v2']['connectome_labels']
        topo = self.snap['v2']['topo']['layers'][0]
        types = {n: topo[i]['type_name'] for i, n in enumerate(L['hidden_nodes'])}
        for n in ('ASEL', 'ASHR', 'ASIL', 'ASJR', 'ASKL', 'ASGR', 'AWCL', 'AFDR', 'ALML', 'PLMR'):
            self.assertTrue(types[n].startswith('Sensory:'), n)
        for n in ('AVAL', 'AVBR', 'PVCL', 'AIYL', 'DVA'):
            self.assertTrue(types[n].startswith('Interneuron:'), n)
            self.assertNotIn('gaba', types[n].lower())
        for n in GABA:
            self.assertTrue(types[n].endswith(':GABA'), n)
        for n in ('DA1', 'DB7', 'VA12', 'VB11', 'AS11', 'SMDDL', 'RMDVR'):
            self.assertTrue(types[n].startswith('Motor:'), n)
        ap = {n: L['neuron_anatomy'][n]['soma_ap'] for n in L['neuron_nodes']}
        self.assertLess(ap['ASEL'], 0.15)
        self.assertGreater(ap['PLML'], 0.9)
        self.assertTrue(0.3 < ap['ALML'] < 0.5)
        self.assertLess(ap['VA1'], ap['VA12'])

    def test_sensory_channels_drive_matching_neuron_classes(self):
        L = self.snap['v2']['connectome_labels']
        proj = L['sensory_projection']
        cls = lambda ch: {A.neuron_class(n) for n in proj[ch]}
        self.assertEqual(len(L['sensory_nodes']), 48)
        self.assertLessEqual({'ASH', 'FLP', 'ALM', 'AVM'}, cls('celegans_s_06_touch_front'))
        self.assertIn('PLM', cls('celegans_s_07_touch_rear'))
        self.assertLessEqual({'ASJ', 'ASK', 'ASH', 'AWB', 'ASI'}, cls('celegans_s_08_light_left'))
        self.assertIn('AFD', cls('celegans_s_10_heat_left'))
        self.assertIn('ASE', cls('celegans_s_12_taste_front_center'))
        self.assertLessEqual({'AWA', 'AWC'}, cls('celegans_s_15_chem_left'))
        self.assertLessEqual({'PHA', 'PHB'}, cls('celegans_s_17_chem_rear_left'))
        self.assertLessEqual({'URX', 'AQR'}, cls('celegans_s_19_flow_front'))
        # Left/right channels only reach same-side cells where sided.
        for n in proj['celegans_s_15_chem_left']:
            self.assertNotEqual(A.side(n), 'right', n)
        # Every B-type motor neuron gets same-side (dorsal DB / ventral VB) curvature.
        db = {n for ch, t in proj.items() if '_bend_dorsal' in ch for n in t if A.neuron_class(n) == 'DB'}
        vb = {n for ch, t in proj.items() if '_bend_ventral' in ch for n in t if A.neuron_class(n) == 'VB'}
        self.assertEqual(db, {f'DB{i}' for i in range(1, 8)})
        self.assertEqual(vb, {f'VB{i}' for i in range(1, 12)})
        self.assertEqual(len(self.snap['legacy24']['connectome_labels']['sensory_nodes']), 24)
        # Head proprioception is a stretch reflex: a ventral head bend
        # stretches the dorsal side and excites SMDD.
        self.assertTrue(any(n.startswith('SMDD') for n in proj['celegans_s_25_bend_ventral01']))
        self.assertTrue(any(n.startswith('SMDV') for n in proj['celegans_s_24_bend_dorsal01']))
        topo = self.snap['v2']['topo']['sensory_nodes']
        self.assertEqual({t['type_name'] for t in topo[:24]}, {'Sensory:transducer'})
        self.assertEqual({t['type_name'] for t in topo[24:]}, {'Sensory:proprioceptor'})
        types = {t['name']: t['bio_params'] for t in self.snap['v2']['net']['neuron_types']}
        self.assertLess(types['Sensory:transducer']['stp_u'], 1.0, 'exteroceptors adapt')
        self.assertEqual(types['Sensory:proprioceptor']['stp_u'], 1.0, 'proprioceptors do not')
        self.assertEqual(self.snap['v2']['net']['spike_io']['input_strategy'], 'threshold')

    def test_outputs_keep_legacy_order(self):
        o = self.snap['v2']['connectome_labels']['output_nodes']
        self.assertEqual(len(o), 96)
        self.assertEqual(o[95], 'MVULVA')
        self.assertEqual(o[0], 'MDL01')
        self.assertNotIn('MVL24', o)

    def test_structure_is_frozen_and_config_matches(self):
        net = self.snap['v2']['net']
        self.assertFalse(net['growth_enabled'])
        self.assertFalse(net['aarnn_import_topology_rewire_enabled'])
        self.assertEqual(net['aarnn_synaptic_scaling_strength'], 0.0)
        self.assertEqual(net['aarnn_dale_strictness'], 0.0)
        self.assertFalse(net['aarnn_plasticity_enabled'])
        self.assertEqual(net['development_stage_mode'], 'manual')
        self.assertFalse(net['sleep_enabled'])
        cfg = json.loads((Path(self.tmp.name) / 'v2.config.json').read_text())
        self.assertEqual(cfg, net)
        # Every typed cell has a complete parameter set (no silent defaults).
        keys = set(net['aarnn_bio'])
        for t in net['neuron_types']:
            self.assertEqual(set(t['bio_params']), keys, t['name'])

    def test_electrical_synapses(self):
        snap = self.snap['v2']
        meta = snap['connectome_labels']['electrical_synapses']
        if meta.get('source') is None:
            self.skipTest('data/celegans/herm_full_edgelist.csv not present')
        g = self.dense(snap['w_gap'][0])
        n = len(g)
        for i in range(n):
            self.assertEqual(g[i][i], 0.0)
            for j in range(i):
                self.assertEqual(g[i][j], g[j][i])
        # The runtime integrates coupling implicitly; conductance follows contacts.
        unit = meta['unit_per_contact']
        self.assertIn('implicit', meta['rule'])
        self.assertAlmostEqual(g[h_idx('AVBL', snap)][h_idx('DB3', snap)], 9 * unit, places=12)
        h = snap['connectome_labels']['hidden_nodes']
        self.assertGreater(g[h.index('AVBL')][h.index('DB3')], 0.0)
        self.assertGreater(g[h.index('AVAL')][h.index('DA7')], 0.0)
        self.assertEqual(meta['pairs'], sum(1 for i in range(n) for j in range(i) if g[i][j] > 0))

    def test_every_electrical_synapse_is_simulated(self):
        snap = self.snap['v2']
        L = snap['connectome_labels']
        meta = L['electrical_synapses']
        if meta.get('source') is None:
            self.skipTest('data/celegans/herm_full_edgelist.csv not present')
        import csv
        H, O, P = L['hidden_nodes'], L['output_nodes'], L['passive_cell_nodes']
        # The 302 neurons keep their indices; passive cells follow them.
        self.assertEqual(L['neuron_nodes'], self.snap['nogap']['connectome_labels']['hidden_nodes'])
        self.assertEqual(len(L['neuron_nodes']), 302)
        self.assertEqual(H, L['neuron_nodes'] + P)
        self.assertTrue(P and all(A.non_neuronal_family(n) for n in P))
        io = L['io_semantics']
        self.assertEqual((io['biological_neuron_count'], io['passive_cell_count'], io['hidden_cell_count']),
                         (302, len(P), len(H)))
        self.assertEqual(snap['net']['num_hidden_per_layer_initial'], len(H))
        # Independent re-parse: every source pair (larger of its two listings)
        # lands on its model cells; vulval muscles are the one MVULVA output.
        h, o = {n: i for i, n in enumerate(H)}, {n: i for i, n in enumerate(O)}

        def cell(x):
            x = re.sub(r'^([A-Z]+)0(\d)$', r'\1\2', x.strip())
            m = re.match(r'^([dv])BWM([LR])(\d+)$', x)
            if m:
                return ('o', f'M{m.group(1).upper()}{m.group(2)}{int(m.group(3)):02d}')
            if re.match(r'^vm\d', x):
                return ('o', 'MVULVA')
            return ('h', x)
        raw = {}
        with (ROOT / meta['source']).open(newline='') as f:
            for row in csv.DictReader(f):
                a, b = row['Source'].strip(), row['Target'].strip()
                if row['Type'].strip() == 'electrical' and a != b:
                    k = tuple(sorted((a, b)))
                    raw[k] = max(raw.get(k, 0), int(row['Weight']))
        self.assertEqual(len(raw), meta['source_pairs'])
        want_h, want_ho, want_oo, merged = defaultdict(int), defaultdict(int), defaultdict(int), 0
        for (ra, rb), c in raw.items():
            (ka, a), (kb, b) = cell(ra), cell(rb)
            for k, x in ((ka, a), (kb, b)):
                self.assertIn(x, h if k == 'h' else o, f'{ra}-{rb}: {x} not held')
            if a == b:
                merged += 1
                self.assertEqual(a, 'MVULVA')
            elif ka == kb == 'h':
                want_h[tuple(sorted((h[a], h[b])))] += c
            elif ka == kb == 'o':
                want_oo[tuple(sorted((o[a], o[b])))] += c
            else:
                (n, m) = (a, b) if ka == 'h' else (b, a)
                want_ho[(o[m], h[n])] += c
        unit = meta['unit_per_contact']
        g, gho, goo = self.dense(snap['w_gap'][0]), self.dense(snap['w_gap_out'][0]), self.dense(snap['w_gap_out'][1])
        got_h = {(j, i): round(g[i][j] / unit) for i in range(len(H)) for j in range(i) if g[i][j]}
        self.assertEqual(got_h, dict(want_h))
        self.assertEqual({(k, j): round(v / unit) for k, r in enumerate(gho) for j, v in enumerate(r) if v}, dict(want_ho))
        self.assertEqual({(j, i): round(goo[i][j] / unit) for i in range(len(O)) for j in range(i) if goo[i][j]},
                         dict(want_oo))
        self.assertEqual(merged, meta['merged_pairs'])
        self.assertEqual(sum(e['pairs'] for f in meta['ledger'].values() for e in f.values()), len(raw))
        self.assertTrue(all(w in ('w_gap', 'w_gap_out[0]', 'w_gap_out[1]', 'merged in MVULVA (no current)')
                            for f in meta['ledger'].values() for w in f))
        # Passive cells: no sensory input, no transmitter release, graded.
        w_in = self.dense(snap['w_in'])
        rec, out = self.dense(snap['w_hh_rec'][0]), self.dense(snap['w_out'])
        types = {t['name']: t['bio_params'] for t in snap['net']['neuron_types']}
        for n in P:
            i = h[n]
            self.assertFalse(any(w_in[i]), n)
            self.assertFalse(any(r[i] for r in rec) or any(r[i] for r in out), f'{n} has chemical output')
            t = snap['topo']['layers'][0][i]['type_name']
            self.assertEqual(t, 'Passive:' + A.non_neuronal_family(n))
            self.assertTrue(types[t]['graded_enabled'])
            self.assertEqual(types[t]['graded_release_max_hz'], 0.0)
            self.assertEqual(types[t]['graded_plateau_mv'], 0.0)
        self.assertTrue(L['passive_cells']['assumed'])
        # Passive membranes scale with area against a neuron: the kernel
        # capacitance tau / R is the area in neuron areas (a spiking neuron
        # has C = 1) and tau is the neuron's.
        pc = L['passive_cells']
        ref = pc['reference_neuron']
        self.assertEqual(pc['membrane_mode'], 'area')
        self.assertEqual(ref['kernel_capacitance'], 1.0)
        families = {A.non_neuronal_family(n) for n in P}
        self.assertEqual(set(pc['parameters']), families)
        for f in families:
            m, t = pc['parameters'][f], types['Passive:' + f]
            self.assertAlmostEqual(t['graded_tau_ms'] / t['graded_input_resistance'],
                                   m['area_um2'] / ref['area_um2'], delta=1e-3 * m['area_um2'] / ref['area_um2'])
            self.assertEqual(t['graded_input_resistance'], m['input_resistance'])
            self.assertEqual(t['graded_tau_ms'], ref['tau_ms'])
        # The hyp7 syncytium wraps the body: thousands of neurons' membrane.
        self.assertGreater(pc['parameters']['hypodermis']['capacitance_rel_neuron'], 1000)
        self.assertEqual(A.non_neuronal_family('intL'), 'stomatointestinal_muscle')
        self.assertEqual(A.non_neuronal_family('anal'), 'anal_depressor_muscle')
        # The neuron wiring is the 302-cell build's, unchanged.
        ng = self.snap['nogap']
        n0 = len(L['neuron_nodes'])
        self.assertEqual([r[:n0] for r in rec[:n0]], self.dense(ng['w_hh_rec'][0]))
        self.assertEqual(w_in[:n0], self.dense(ng['w_in']))
        self.assertEqual([r[:n0] for r in out], self.dense(ng['w_out']))
        self.assertEqual(snap['net']['aarnn_inhibitory_fraction'], ng['net']['aarnn_inhibitory_fraction'])
        self.assertEqual(ng['connectome_labels']['passive_cell_nodes'], [])
        # Busbice chemical pairs Cook records as electrical only are ledgered.
        ov = meta['chemical_overlap']
        self.assertEqual(ov['chemical_pairs_electrical_only_in_cook'], len(ov['pairs']))
        got, _ = self.signed_counts(snap)
        for pre, post, w in ov['pairs']:
            self.assertAlmostEqual(got[(pre, post)], w, places=9)

    def test_graded_motor_neurons_and_muscles(self):
        snap = self.snap['graded']
        L = snap['connectome_labels']
        net = snap['net']
        types = {t['name']: t['bio_params'] for t in net['neuron_types']}
        cell = {n: snap['topo']['layers'][0][i]['type_name'] for i, n in enumerate(L['hidden_nodes'])}
        # The graded build changes cell dynamics only, never the wiring.
        self.assertEqual(snap['w_hh_rec'], self.snap['v2']['w_hh_rec'])
        self.assertEqual(snap['w_out'], self.snap['v2']['w_out'])
        self.assertEqual(snap['w_in'], self.snap['v2']['w_in'])
        graded = set(L['weights']['graded_motor_neurons'])
        for n in L['neuron_nodes']:
            motor = A.class_info(n).modality == A.MOTOR
            spiking_motor = A.neuron_class(n) in ('AVL', 'DVB')
            self.assertEqual(n in graded, motor and not spiking_motor, n)
            self.assertEqual(types[cell[n]]['graded_enabled'], n in graded, n)
        # B-type cells are bistable (plateau > 4 x slope); others are not.
        for n in graded:
            b = types[cell[n]]
            bistable = b['graded_plateau_mv'] > 4 * b['graded_plateau_slope_mv']
            self.assertEqual(bistable, A.neuron_class(n) in ('DB', 'VB'), n)
            self.assertEqual(b['graded_release_max_hz'], 20.0)
        # Transmitter polarity survives the type suffix.
        self.assertTrue(cell['DD1'].startswith('Motor:GABA:graded'))
        self.assertTrue(cell['AVL'] == 'Motor:GABA' and not types['Motor:GABA']['graded_enabled'])
        # Muscles are graded and send a 500 Hz (one event per 2 ms frame) pulse-density code.
        for name in ('Muscle:body_wall', 'Muscle:non_locomotor'):
            self.assertTrue(types[name]['graded_enabled'])
            self.assertEqual(types[name]['graded_release_max_hz'], 500.0)
        # Network default and the spiking build stay spiking, with complete keys.
        self.assertFalse(net['aarnn_bio']['graded_enabled'])
        v2_types = [t for t in self.snap['v2']['net']['neuron_types'] if not t['name'].startswith('Passive:')]
        self.assertFalse(any(t['bio_params']['graded_enabled'] for t in v2_types))
        for t in net['neuron_types']:
            self.assertEqual(set(t['bio_params']), set(net['aarnn_bio']), t['name'])

    def test_b_type_stretch_receptor_mapping(self):
        # Boyle, Berri & Cohen (2012): DB integrates dorsal-side stretch
        # (ventral bend) locally and posteriorly over half the body.
        L = self.snap['bbc']['connectome_labels']
        proj = L['sensory_projection']
        H = L['hidden_nodes']
        w = self.dense(self.snap['bbc']['w_in'])
        names = L['sensory_nodes']
        for n in L['neuron_nodes']:
            cls = A.neuron_class(n)
            if cls not in ('DB', 'VB'):
                continue
            drive = {}
            for ch, targets in proj.items():
                if '_bend_' in ch and n in targets:
                    drive[ch] = w[H.index(n)][names.index(ch)]
            want = '_bend_ventral' if cls == 'DB' else '_bend_dorsal'
            self.assertTrue(drive and all(want in ch for ch in drive), (n, sorted(drive)))
            aps = [0.06 + 0.88 * (int(ch[-2:]) - 1) / 11 for ch in drive]
            self.assertTrue(all(ap >= A.soma_ap(n) - 0.05 for ap in aps), n)
            self.assertLessEqual(max(aps), A.soma_ap(n) + 0.5 + 1e-9)
            # Field-normalised: the summed gain is b_gain for every neuron.
            unit_gain = sum(drive.values())
            self.assertAlmostEqual(unit_gain, next(iter(drive.values())) * len(drive), places=9)
        self.assertEqual(L['weights']['proprioception']['b_mode'], 'stretch')
        # Anterior field: samples from half a body anterior to the soma up to the soma.
        La = self.snap['anterior']['connectome_labels']
        spacing = 0.88 / 11
        for ch, targets in La['sensory_projection'].items():
            if '_bend_' not in ch:
                continue
            ap = 0.06 + 0.88 * (int(ch[-2:]) - 1) / 11
            for n in targets:
                if A.neuron_class(n) in ('DB', 'VB'):
                    self.assertTrue(A.soma_ap(n) - 0.5 - 1e-9 <= ap <= A.soma_ap(n) + 1e-9
                                    or abs(ap - A.soma_ap(n)) <= spacing, (n, ch))

    def test_graded_command_interneurons_and_tonic_drive(self):
        snap = self.snap['forward']
        L = snap['connectome_labels']
        types = {t['name']: t['bio_params'] for t in snap['net']['neuron_types']}
        cell = {n: snap['topo']['layers'][0][i]['type_name'] for i, n in enumerate(L['hidden_nodes'])}
        self.assertEqual(snap['w_hh_rec'], self.snap['v2']['w_hh_rec'])
        self.assertEqual(snap['w_gap'], self.snap['v2']['w_gap'])
        for n, tonic in (('AVBL', 2.5), ('AVBR', 2.5), ('AVAL', -1.0), ('AVAR', -1.0)):
            self.assertEqual(cell[n], f'Interneuron:acetylcholine:graded:{A.neuron_class(n)}')
            self.assertTrue(types[cell[n]]['graded_enabled'])
            self.assertEqual(types[cell[n]]['tonic_current'], tonic)
        # Other interneurons stay spiking without bias; B-type keep their plateau.
        for n in ('AVDL', 'PVCL', 'AIBL'):
            self.assertFalse(types[cell[n]]['graded_enabled'], n)
            self.assertEqual(types[cell[n]]['tonic_current'], 0.0)
        self.assertEqual(types[cell['DB3']]['graded_plateau_mv'], 22.0)
        self.assertEqual(types[cell['DA3']]['graded_plateau_mv'], 0.0)
        self.assertEqual(L['weights']['tonic_current'], {'AVB': 2.5, 'AVA': -1.0})
        self.assertEqual(snap['net']['aarnn_bio']['tonic_current'], 0.0)
        for t in snap['net']['neuron_types']:
            self.assertEqual(set(t['bio_params']), set(snap['net']['aarnn_bio']), t['name'])

    def test_isolated_bbc_circuit(self):
        circuit = {'DB', 'VB', 'DD', 'VD'}
        full, iso, avb = self.snap['bbc_full'], self.snap['isolated'], self.snap['isolated_avb']
        H = iso['connectome_labels']['hidden_nodes']
        O = iso['connectome_labels']['output_nodes']
        cls = [None if A.non_neuronal_family(n) else A.neuron_class(n) for n in H]
        rec_f, rec_i, rec_a = (self.dense(x['w_hh_rec'][0]) for x in (full, iso, avb))
        out_f, out_i = self.dense(full['w_out']), self.dense(iso['w_out'])
        gap_f, gap_i, gap_a = (self.dense(x['w_gap'][0]) for x in (full, iso, avb))
        n = len(H)
        for i in range(n):
            for j in range(n):
                onto_circuit = cls[i] in circuit
                if onto_circuit and cls[j] not in circuit:
                    self.assertEqual(rec_i[i][j], 0.0, (H[j], H[i]))
                else:
                    self.assertEqual(rec_i[i][j], rec_f[i][j], (H[j], H[i]))
                touches = (cls[i] in circuit) != (cls[j] in circuit)
                self.assertEqual(gap_i[i][j], 0.0 if touches else gap_f[i][j], (H[i], H[j]))
                # Add-back restores AVB's synapses and gap junctions onto the circuit.
                if onto_circuit and cls[j] == 'AVB':
                    self.assertEqual(rec_a[i][j], rec_f[i][j])
                    self.assertEqual(gap_a[i][j], gap_f[i][j])
        for k in range(len(O)):
            for j in range(n):
                self.assertEqual(out_i[k][j], out_f[k][j] if cls[j] in circuit else 0.0, (H[j], O[k]))
        self.assertTrue(any(out_i[k][j] for k in range(len(O)) for j in range(n)))
        # Stretch input to the circuit is unchanged; the result is a subset of the full wiring.
        self.assertEqual(iso['w_in'], full['w_in'])
        iso_meta = iso['connectome_labels']['weights']['isolation']
        self.assertEqual(iso_meta['mode'], 'bbc')
        self.assertGreater(iso_meta['removed']['neuromuscular'], 0)
        self.assertEqual(avb['connectome_labels']['weights']['isolation']['added_back'], ['AVB'])
        # bbc-minimal: only B -> contralateral D and D -> B links, no circuit gaps.
        mini = self.snap['minimal']
        rec_m, gap_m = self.dense(mini['w_hh_rec'][0]), self.dense(mini['w_gap'][0])
        allowed = {('VB', 'DD'), ('DB', 'VD'), ('VD', 'VB'), ('DD', 'DB')}
        kinds = set()
        for i in range(n):
            for j in range(n):
                if cls[i] in circuit:
                    if rec_m[i][j]:
                        kinds.add((cls[j], cls[i]))
                    self.assertEqual(rec_m[i][j], rec_f[i][j] if (cls[j], cls[i]) in allowed else 0.0)
                    self.assertEqual(gap_m[i][j], 0.0)
        self.assertLessEqual({('VB', 'DD'), ('DB', 'VD'), ('VD', 'VB')}, kinds)
        self.assertEqual(self.dense(mini['w_out']), out_i)
        # Neuron-muscle gap junctions follow the neuromuscular rule.
        if iso['w_gap_out']:
            gho = self.dense(iso['w_gap_out'][0])
            for k in range(len(O)):
                for j in range(n):
                    if gho[k][j] and cls[j] is not None:  # passive (muscle) cells keep their coupling
                        self.assertIn(cls[j], circuit, (H[j], O[k]))
            self.assertEqual(iso['w_gap_out'][1], full['w_gap_out'][1], 'muscle-muscle coupling is kept')

    def test_isolation_filters_neuron_muscle_gap_junctions(self):
        import build_celegans_network_json as B
        from collections import Counter
        saved = dict(B.ISOLATE)
        try:
            pairs = {('DB1', 'VB2'): 3, ('AVBL', 'DB3'): 9, ('AVAL', 'AVAR'): 4}
            nm = {('DD1', 'MVL08'): 2, ('AVL', 'MDL01'): 1, ('AVBL', 'MVR05'): 1}
            B.ISOLATE.update(mode=None, add=[])
            self.assertEqual(B.isolate_electrical(pairs, nm, Counter()), (pairs, nm))
            B.ISOLATE.update(mode='bbc', add=[])
            removed = Counter()
            kept, kept_nm = B.isolate_electrical(pairs, nm, removed)
            self.assertEqual(kept, {('DB1', 'VB2'): 3, ('AVAL', 'AVAR'): 4})
            self.assertEqual(kept_nm, {('DD1', 'MVL08'): 2})
            self.assertEqual(removed, Counter(electrical_pairs=1, electrical_neuromuscular_pairs=2))
            B.ISOLATE.update(mode='bbc', add=['AVB'])
            kept, kept_nm = B.isolate_electrical(pairs, nm, Counter())
            self.assertEqual(kept, pairs)
            self.assertEqual(kept_nm, {('DD1', 'MVL08'): 2, ('AVBL', 'MVR05'): 1})
        finally:
            B.ISOLATE.clear()
            B.ISOLATE.update(saved)


    def cook_rows(self):
        import csv
        norm = lambda x: re.sub(r'^([A-Z]+)0(\d)$', r'\1\2', x.strip())
        with (ROOT / 'data/celegans/herm_full_edgelist.csv').open(newline='') as f:
            return [(norm(r['Source']), norm(r['Target']), int(r['Weight']), r['Type'].strip()) for r in csv.DictReader(f)]

    def cook_expected(self, hidden, neurons=None):
        """Independent Cook 2019 chemical parse: body-wall muscles -> MDL/MDR/
        MVL/MVR01-24, vm1/vm2 -> MVULVA, other non-neuronal targets -> their
        passive cells; GABAergic synapses onto anything but a neuron negative."""
        neurons = hidden if neurons is None else neurons

        def target(b):
            if b in hidden:
                return b
            m = re.match(r'^([dv])BWM([LR])(\d+)$', b)
            if m:
                return f'M{m.group(1).upper()}{m.group(2)}{int(m.group(3)):02d}'
            return 'MVULVA' if b.startswith(('vm1', 'vm2')) else None
        want, other, total = defaultdict(int), 0, 0
        for a, b, w, kind in self.cook_rows():
            if kind != 'chemical':
                continue
            total += w
            t = target(b)
            if a not in hidden or t is None:
                other += w
                continue
            want[(a, t)] += -w if (t not in neurons and a in GABA) else w
        return dict(want), other, total

    def test_cook_is_the_default_and_every_chemical_synapse_is_imported(self):
        if not (ROOT / 'data/celegans/herm_full_edgelist.csv').exists():
            self.skipTest('data/celegans/herm_full_edgelist.csv not present')
        got, L = self.signed_counts(self.snap['cook_source'])
        want, other, total = self.cook_expected(set(L['hidden_nodes']), set(L['neuron_nodes']))
        self.assertEqual(other, 0, 'every Cook chemical synapse reaches a held cell')
        passive = set(L['passive_cell_nodes'])
        self.assertTrue(any(k[1] in passive for k in want), 'synapses onto passive cells are simulated')
        self.assertEqual(set(got), set(want), 'missing or extra synapses')
        for k, v in want.items():
            self.assertAlmostEqual(got[k], v, places=9, msg=k)
        meta = L['chemical_synapses']
        self.assertEqual(meta['schema'], 'celegans-cook2019-chemical-v1')
        self.assertEqual(self.snap['cook']['connectome_labels']['chemical_synapses']['schema'], meta['schema'])
        led = meta['ledger']
        kept = sum(v['synapses'] for v in led.values() if v['status'].startswith('simulated'))
        accounted = sum(v['synapses'] for v in led.values() if not v['status'].startswith('simulated'))
        self.assertEqual(kept, sum(abs(v) for v in want.values()))
        self.assertEqual(accounted, other)
        self.assertEqual(kept + accounted, total, 'every Cook chemical synapse is accounted')
        # The unit is set by synapses onto neurons and muscles; passive-cell
        # synapses share it and are the only ones allowed past |w| = 1.
        W = L['weights']
        self.assertEqual(W['max_abs_synapse_count'], max(abs(v) for k, v in want.items() if k[1] not in passive))
        self.assertAlmostEqual(W['unit_per_synapse'], 1.0 / W['max_abs_synapse_count'], places=15)
        over = {(pre, post) for pre, post, _, _ in W['weights_over_1']}
        self.assertEqual(over, {k for k, v in want.items() if abs(v) * W['unit_per_synapse'] > 1.0})
        self.assertTrue(over and all(post in passive for _, post in over))

    def test_cook_holds_busbice_gap_pairs_as_gap_junctions_only(self):
        if not (ROOT / 'data/celegans/herm_full_edgelist.csv').exists():
            self.skipTest('data/celegans/herm_full_edgelist.csv not present')
        snap = self.snap['cook']
        L = snap['connectome_labels']
        H = L['hidden_nodes']
        h = {n: i for i, n in enumerate(H)}
        rec, gap = self.dense(snap['w_hh_rec'][0]), self.dense(snap['w_gap'][0])
        want, _, _ = self.cook_expected(set(H), set(L['neuron_nodes']))
        gap_pairs = {tuple(sorted((a, b))) for a, b, _, k in self.cook_rows() if k == 'electrical' and a in h and b in h and a != b}
        only_gap = [k for k in self.pairs if k[1] in h and k not in want and tuple(sorted(k)) in gap_pairs]
        self.assertEqual(len(only_gap), L['chemical_synapses']['busbice_2014_comparison']['busbice_only_pairs_that_are_cook_gap_junctions'])
        self.assertGreater(len(only_gap), 500)
        for pre, post in only_gap:
            self.assertEqual(rec[h[post]][h[pre]], 0.0, (pre, post))
            self.assertGreater(gap[h[post]][h[pre]], 0.0, (pre, post))
        # A pair Cook lists as both stays both.
        both = [k for k in want if k[1] in h and tuple(sorted(k)) in gap_pairs]
        self.assertTrue(both)
        for pre, post in both:
            self.assertNotEqual(rec[h[post]][h[pre]], 0.0)
            self.assertGreater(gap[h[post]][h[pre]], 0.0)

    def test_cook_keeps_the_body_contracts(self):
        for name, sensory in (('cook', 48), ('cook24', 24)):
            L = self.snap[name]['connectome_labels']
            self.assertEqual(len(L['sensory_nodes']), sensory, name)
            self.assertEqual(L['sensory_nodes'], self.snap['v2' if sensory == 48 else 'legacy24']['connectome_labels']['sensory_nodes'])
            self.assertEqual(L['output_nodes'], self.snap['v2']['connectome_labels']['output_nodes'], name)
            self.assertEqual(len(L['neuron_nodes']), 302)
            self.assertEqual(L['hidden_nodes'], L['neuron_nodes'] + L['passive_cell_nodes'])
            ref = self.snap['v2' if sensory == 48 else 'legacy24']
            self.assertEqual(L['neuron_nodes'], ref['connectome_labels']['neuron_nodes'])
            w, wr = self.dense(self.snap[name]['w_in']), self.dense(ref['w_in'])
            self.assertEqual(w[:302], wr[:302], name)
            self.assertFalse(any(any(r) for r in w[302:]), 'passive cells have no sensory input')

    def test_muscle_gap_junctions_are_output_coupling(self):
        snap = self.snap['cook']
        meta = snap['connectome_labels']['electrical_synapses']
        if meta.get('source') is None:
            self.skipTest('data/celegans/herm_full_edgelist.csv not present')
        L = snap['connectome_labels']
        H, O = L['hidden_nodes'], L['output_nodes']
        ho, oo = (self.dense(m) for m in snap['w_gap_out'])
        self.assertEqual((len(ho), len(ho[0]), len(oo), len(oo[0])), (96, len(H), 96, 96))
        for i in range(96):
            self.assertEqual(oo[i][i], 0.0)
            for j in range(i):
                self.assertEqual(oo[i][j], oo[j][i])
        led = meta['ledger']
        self.assertEqual(sum(e['pairs'] for v in led.values() for e in v.values()), meta['source_pairs'])
        self.assertEqual(led['body_wall_muscle-body_wall_muscle']['w_gap_out[1]']['pairs'],
                         sum(1 for i in range(96) for j in range(i) if oo[i][j] > 0))
        # Source pairs onto the vulval muscles merge into MVULVA's model pairs.
        self.assertEqual(meta['output_pairs'], sum(1 for r in ho for x in r if x > 0))
        self.assertGreaterEqual(sum(v.get('w_gap_out[0]', {}).get('pairs', 0) for v in led.values()), meta['output_pairs'])
        unit = meta['output_unit_per_contact']
        want = {}
        for a, b, w, k in self.cook_rows():
            m = [re.match(r'^([dv])BWM([LR])(\d+)$', x) for x in (a, b)]
            if k == 'electrical' and m[0] and m[1] and a != b:
                key = tuple(sorted(f'M{x.group(1).upper()}{x.group(2)}{int(x.group(3)):02d}' for x in m))
                want[key] = max(want.get(key, 0), w)
        for (a, b), c in want.items():
            self.assertAlmostEqual(oo[O.index(a)][O.index(b)], c * unit, places=12, msg=(a, b))
        def named(sn):
            Ls = sn['connectome_labels']
            hn, on = Ls['hidden_nodes'], Ls['output_nodes']
            g, gho, goo = (self.dense(m) for m in (sn['w_gap'][0], *sn['w_gap_out']))
            return ({(hn[i], hn[j]): v for i, r in enumerate(g) for j, v in enumerate(r) if v},
                    {(on[k], hn[j]): v for k, r in enumerate(gho) for j, v in enumerate(r) if v},
                    {(on[i], on[j]): v for i, r in enumerate(goo) for j, v in enumerate(r) if v})
        self.assertEqual(named(snap), named(self.snap['v2']), 'electrical synapses do not depend on the chemical source')


if __name__ == '__main__':
    unittest.main()
