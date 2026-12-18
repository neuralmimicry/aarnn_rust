#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""SIM-CONTENT-001: real catalogue generation, adapter assets and spatial oracles."""
import hashlib
import json
import math
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / 'scripts'))
import sim_content
from robot_profiles import LEGACY_TYPES, PROFILES
from run_nao_combo_webots import create_nao_runtime_world

ROOT = sim_content.ROOT


class ContentParity(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.catalogue = sim_content.compile_catalog()

    def test_exports_match_the_authoritative_compiler(self):
        from regenerate_simulator_assets import generated_assets
        for path, expected in generated_assets():
            with self.subTest(path=path):
                self.assertTrue(path.exists(), str(path))
                self.assertEqual(path.read_text(), expected)
        raw = json.dumps({k:v for k,v in self.catalogue.items() if k!='digest'},sort_keys=True,separators=(',',':')).encode()
        self.assertEqual(hashlib.sha256(raw).hexdigest(), self.catalogue['digest'])

    def test_habitats_have_bounded_spatially_distinct_content(self):
        habitats = self.catalogue['habitats']
        self.assertEqual({h['id'] for h in habitats}, {'agar','orchard','terrain','room','stream'})
        self.assertEqual(len({json.dumps(h['objects']) for h in habitats}),5)
        for h in habitats:
            self.assertTrue(50 < len(h['objects']) <= 256)
            self.assertTrue(any(o['cue'] for o in h['objects']))
            self.assertTrue(any(o['collision'] for o in h['objects']))
            ids=[]
            for o in h['objects']:
                ids.append(o['id'])
                self.assertIn(o['shape'], ('box','sphere','cylinder'))
                self.assertTrue(all(math.isfinite(v) for v in o['position']+o['size']+o['colour']))
                self.assertTrue(all(v>0 for v in o['size']))
                self.assertTrue(all(0<=v<=1 for v in o['colour']))
            self.assertEqual(len(ids),len(set(ids)))

    def test_profiles_preserve_channel_identity_and_biology_landmarks(self):
        profiles=self.catalogue['profiles']
        # This catalogue is the preserved six-profile visual representation.
        # Native expansion records have separate physics/IO freshness checks.
        self.assertEqual({p['id'] for p in profiles},set(LEGACY_TYPES))
        self.assertTrue(set(LEGACY_TYPES).issubset(PROFILES))
        for p in profiles:
            ref=PROFILES[p['id']]
            # The catalogue carries the cross-engine device contract; the MuJoCo
            # worm profile adds 24 proprioceptive bend channels (48 inputs).
            expected_sensory = 24 if p['id'] == 'celegans' else ref.sensory
            self.assertEqual((p['sensory'],p['output']),(expected_sensory,ref.output))
            self.assertTrue(20<len(p['parts'])<512)
            self.assertFalse(any(o['collision'] for o in p['parts']))
            if p['id']!='nao':
                self.assertEqual(len(p['sensor_names']),p['sensory'])
                self.assertEqual(len(p['output_names']),p['output'])
                self.assertEqual(len(set(p['sensor_names'])),p['sensory'])
        worm=next(p for p in profiles if p['id']=='celegans')
        self.assertFalse(any('eye' in o['id'] for o in worm['parts']))
        self.assertTrue(any(o['id'].startswith('pharynx') for o in worm['parts']))
        self.assertEqual(sum(o['id'].startswith('muscle_') for o in worm['parts']), 95)
        names=worm['output_names']
        for segment,row in enumerate(worm['muscle_channels']):
            for group,index in zip(('MDL','MDR','MVL','MVR'),row):
                if index>=0: self.assertTrue(names[index].endswith(f'_{group}{segment+1:02}'))
        self.assertNotIn(names.index('celegans_o_095_MVULVA'),sum(worm['muscle_channels'],[]))
        nao=next(p for p in profiles if p['id']=='nao')
        room=next(h for h in self.catalogue['habitats'] if h['id']=='room')
        table=next(o for o in room['objects'] if o['id']=='table_top')
        self.assertLess(table['position'][2]+table['size'][2]/2,nao['body_length']*.75,
                        'table must be below shoulder reach in the shared humanoid reference')
        banc=next(p for p in profiles if p['id']=='drosophila_banc')
        fafb=next(p for p in profiles if p['id']=='drosophila_fafb')
        self.assertEqual(banc['parts'],fafb['parts'])
        self.assertNotEqual(banc['output_names'],fafb['output_names'])

    def test_hexapod_joint_contract_is_mapped_in_all_engines(self):
        """Keep the six insect-style legs and their 18 named joints aligned."""
        profile = next(p for p in self.catalogue['profiles'] if p['id'] == 'hexapod')
        output_names = profile['output_names']
        legs = ('lf', 'lm', 'lr', 'rf', 'rm', 'rr')
        joints = ('coxa', 'femur', 'tibia')
        expected = [
            f'hex_o_{i:03}_{legs[i // 3]}_{joints[i % 3]}'
            for i in range(len(legs) * len(joints))
        ]
        self.assertEqual(output_names, expected)
        self.assertEqual(len(output_names), 18)

        # The shared WebGL/visual representation contains three articulated
        # segments and a foot for each of the three longitudinal rows on both
        # sides.  This catches a six-leg count that is only cosmetic.
        for side in (-1, 1):
            for row in range(3):
                anchor = f'leg_{side}_{row}'
                parts = [part for part in profile['parts'] if part['anchor'] == anchor]
                self.assertEqual(sum(part['id'].startswith('servo_') for part in parts), 3)
                self.assertEqual(sum(part['id'].startswith('link_') for part in parts), 3)
                self.assertEqual(sum(part['id'].startswith('foot_') for part in parts), 1)

        webots = (ROOT / 'webots_world/protos/HexapodRobot.proto').read_text()
        motors = re.findall(
            r'RotationalMotor\s*\{\s*name\s+"([^"]+)"(?P<body>.*?)\n\s*\}',
            webots, re.DOTALL)
        self.assertEqual([name for name, _ in motors], output_names)
        for name, body in motors:
            self.assertRegex(body, r'\bminPosition\s+-?[0-9.]+')
            self.assertRegex(body, r'\bmaxPosition\s+-?[0-9.]+')
            self.assertRegex(body, r'\bmaxVelocity\s+[0-9.]+')
            self.assertRegex(body, r'\bmaxTorque\s+[0-9.]+')
            channel = int(name.split('_')[2])
            sensor = name.replace(
                f'hex_o_{channel:03d}', f'hex_s_{channel:02d}', 1)
            self.assertRegex(
                webots,
                rf'PositionSensor\s*\{{\s*name\s+"{re.escape(sensor)}"',
            )
        attachments = re.findall(
            r'# (Left|Right)-(front|mid|rear) leg\s+Transform\s*\{\s*translation\s+([^\n]+)\s+rotation 0 0 1 ([^\n]+)',
            webots)
        self.assertEqual([(side, row) for side, row, _, _ in attachments], [
            ('Left', 'front'), ('Left', 'mid'), ('Left', 'rear'),
            ('Right', 'front'), ('Right', 'mid'), ('Right', 'rear'),
        ])
        expected_attachment_positions = {
            ('Left', 'front'): (0.105, 0.085, 1.1000),
            ('Left', 'mid'): (0.000, 0.085, 1.5708),
            ('Left', 'rear'): (-0.105, 0.085, 2.0416),
            ('Right', 'front'): (0.105, -0.085, -1.1000),
            ('Right', 'mid'): (0.000, -0.085, -1.5708),
            ('Right', 'rear'): (-0.105, -0.085, -2.0416),
        }
        for side, row, values, angle in attachments:
            x, y, z = map(float, values.split())
            expected_x, expected_y, expected_angle = expected_attachment_positions[(side, row)]
            self.assertAlmostEqual(x, expected_x, places=4)
            self.assertAlmostEqual(y, expected_y, places=4)
            self.assertAlmostEqual(z, -0.006, places=4)
            self.assertAlmostEqual(float(angle), expected_angle, places=4)
        self.assertTrue(all(y > 0 for s, _, values, _ in attachments[:3]
                            for y in [float(values.split()[1])]))
        self.assertTrue(all(y < 0 for s, _, values, _ in attachments[3:]
                            for y in [float(values.split()[1])]))

        # Keep the dedicated hexapod world and the alternate mixed-scene fixture
        # on the articulated robot; the primary mixed scene demonstrates two worms.
        for world_name in ('hexapod_neuroworld.wbt', 'multi_neuroworld_test.wbt'):
            world = (ROOT / 'webots_world/worlds' / world_name).read_text()
            self.assertIn('HexapodRobot.proto', world)
            self.assertRegex(world, r'(?m)^HexapodRobot\s*\{')

        multi_world = (ROOT / 'webots_world/worlds/multi_neuroworld.wbt').read_text()
        self.assertEqual(len(re.findall(r'(?m)^CelegansRobot\s*\{', multi_world)), 2)
        self.assertEqual(re.findall(r'"NM_BRAINS=([^"]+)"', multi_world),
                         ['celegans_01', 'celegans_02'])

        nao_catalog = next(
            item for item in json.loads((ROOT / 'webots_service/default_catalog.json').read_text())
            if item['id'] == 'nao'
        )
        self.assertEqual(nao_catalog['world_path'], 'webots_world/worlds/nao_neuroworld.wbt')
        self.assertEqual(nao_catalog['config_path'], 'webots_world/configs/config_nao_webots.json')
        nao_world = ROOT / nao_catalog['world_path']
        nao_text = nao_world.read_text()
        self.assertIn('name "NAO_01"', nao_text)
        self.assertIn('"NM_BRAINS=nao_01"', nao_text)
        self.assertEqual(len(re.findall(r'(?m)^Nao\s*\{', nao_text)), 1)

        with tempfile.TemporaryDirectory() as folder:
            runtime_world = Path(folder) / 'nao-runtime.wbt'
            create_nao_runtime_world(
                network_id='nao-contract-test',
                base_world=nao_world,
                target_world=runtime_world,
            )
            runtime_text = runtime_world.read_text()
        self.assertIn('"NM_BRAINS=nao-contract-test"', runtime_text)
        self.assertIn('"NM_SENSORS_nao-contract-test=', runtime_text)
        self.assertNotIn('"NM_BRAINS=nao_01"', runtime_text)

        unity = (ROOT / 'sim/unity/Assets/NeuralMimicry/Runtime/Robots/NmHexapodRobot.cs').read_text()
        for marker in (
            'private const int NumLegs         = 6;',
            'private const int JointsPerLeg    = 3;',
            'public override string[] ActuatorNames => NmHabitat.Profile(this).output_names;',
            'ArticulationJointType.RevoluteJoint',
            'private float _coxaLimit', 'private float _femurLimit', 'private float _tibiaLimit',
            'DriveArticulationActivation(_legJoints[l, j], outputs[idx], 0)',
        ):
            self.assertIn(marker, unity)
        self.assertIn('0.5f + 0.5f * Mathf.Clamp01(activation)',
                      (ROOT / 'sim/unity/Assets/NeuralMimicry/Runtime/NmRobotBase.cs').read_text())

        unreal = (ROOT / 'sim/unreal/Source/NmAerBridge/Private/Robots/NmHexapodActor.cpp').read_text()
        for marker in (
            'const FVector LegAttach[6]',
            'const char* JointNames[] = {"coxa", "femur", "tibia"}',
            'Joint->SetAngularDriveMode(EAngularDriveMode::TwistAndSwing)',
            'Joint->SetAngularDriveParams(350.f, 35.f, 1200000.f)',
            'LegJoints.Add(Joint)',
        ):
            self.assertIn(marker, unreal)
        self.assertEqual(unreal.count('LegJoints.Add(Joint)'), 1)
        shared = (ROOT / 'sim/unreal/Source/NmAerBridge/Private/NmSharedContent.cpp').read_text()
        self.assertIn('bOutputs ? TEXT("output_names") : TEXT("sensor_names")', shared)

    def test_hexapod_joint_contract_is_mapped_on_the_real_freenove_robot(self):
        """The real Freenove Big Hexapod (FNK0052) drives the twin's 18 joints.

        Sibling of the all-engines check: the real-robot bridge
        (crates/aarnn-body-freenove) reads this map, so every twin joint must
        resolve to exactly one leg servo, the twin's gait must fit inside the
        real joint limits, and every sensory kind of the twin's record must
        have a declared real-robot source (measured, estimated, constant or
        unavailable with a neutral value), so no channel is dropped."""
        import hexapod_kinematics
        profile = next(p for p in self.catalogue['profiles'] if p['id'] == 'hexapod')
        output_names = profile['output_names']
        hw = json.loads((ROOT / 'crates/aarnn-body-freenove/data/freenove_hexapod_map.json').read_text())
        self.assertEqual(hw['twin_profile'], 'hexapod')
        legs = {leg['twin']: leg for leg in hw['legs']}
        self.assertEqual(sorted(legs), ['lf', 'lm', 'lr', 'rf', 'rm', 'rr'])
        # Freenove numbers its legs 1..6 clockwise from the front right.
        self.assertEqual({k: v['freenove_leg'] for k, v in legs.items()},
                         {'rf': 1, 'rm': 2, 'rr': 3, 'lr': 4, 'lm': 5, 'lf': 6})
        boards = {b['first_channel']: b['address'] for b in hw['pca9685']['boards']}
        self.assertEqual(boards, {0: 0x41, 16: 0x40})
        head = {hw['head_servos']['tilt_channel'], hw['head_servos']['pan_channel']}
        channels = []
        for name in output_names:
            _, _, _, leg, joint = name.split('_')
            channel = legs[leg]['channels'][joint]
            self.assertIn(channel, range(32), name)
            self.assertNotIn(channel, head, name)
            channels.append(channel)
        self.assertEqual(len(set(channels)), 18, 'one servo per twin joint')
        for joint in ('coxa', 'femur', 'tibia'):
            self.assertIn(hw['joint_directions'][joint], (-1, 1))

        limits = hw['default_limits_deg']
        def bounds(side, joint):
            return limits[joint] if joint == 'coxa' else limits[f'{joint}_{"left" if side == "l" else "right"}']
        poses = [dict(sx=sx / 10, lift=lift, stride=0.06, turn=turn, height=0.10, step_height=0.04, reach=0.09)
                 for sx in range(-5, 6) for lift in (0.0, 1.0) for turn in (-0.3, 0.0, 0.3)]
        poses.append(dict(height=hw['safe_pose']['height_m'], reach=hw['safe_pose']['reach_m']))
        for side, row in hexapod_kinematics.LEGS:
            for pose in poses:
                q = hexapod_kinematics.joint_targets(side, row, **pose)
                for joint, value in zip(('coxa', 'femur', 'tibia'), q):
                    low, high = bounds(side, joint)
                    with self.subTest(leg=side + row, joint=joint, pose=pose):
                        self.assertGreaterEqual(math.degrees(value), low)
                        self.assertLessEqual(math.degrees(value), high)
                        servo = 90 + hw['joint_directions'][joint] * math.degrees(value)
                        self.assertTrue(0 <= servo <= 180)

        record = json.loads((ROOT / 'sim/content/embodiments/generated/hexapod.json').read_text())
        kinds = {sensor['kind'] for sensor in record['io']['sensors']}
        sources = hw['sensor_sources']
        self.assertTrue(kinds <= set(sources), sorted(kinds - set(sources)))
        for kind in kinds:
            self.assertIn(sources[kind]['provenance'],
                          ('measured', 'estimated', 'constant', 'unavailable'), kind)
        self.assertEqual(record['io']['output_names'], output_names)

    def test_webots_neural_outputs_have_motor_routes_for_every_local_robot(self):
        """A quiet actuator must be a neural value, not an unmatched device name."""
        proto_by_kind = {
            'celegans': ('CelegansRobot.proto', 24),
            'drosophila_banc': ('DrosophilaBancRobot.proto', 26),
            'drosophila_fafb': ('DrosophilaFafbRobot.proto', 26),
            'hexapod': ('HexapodRobot.proto', 0),
            'zebrafish': ('ZebrafishRobot.proto', 1),
        }
        profiles = {p['id']: p for p in self.catalogue['profiles']}
        for kind, (proto, derived_count) in proto_by_kind.items():
            with self.subTest(robot=kind):
                text = (ROOT / 'webots_world/protos' / proto).read_text()
                motors = re.findall(
                    r'(?:RotationalMotor|LinearMotor)\s*\{\s*name\s+"([^"]+)"',
                    text,
                )
                outputs = profiles[kind]['output_names']
                self.assertEqual(len(motors), len(set(motors)))
                self.assertEqual(outputs, sorted(set(outputs) & set(motors)))
                self.assertEqual(len(motors) - len(outputs), derived_count)

        # NAO is an official external Webots PROTO. Its 40-channel contract is
        # checked here; live device discovery remains the runtime oracle.
        nao_config = json.loads(
            (ROOT / 'webots_world/configs/config_nao_webots.json').read_text()
        )
        self.assertEqual(nao_config['num_output_neurons'], 40)
        builder = (ROOT / 'scripts/build_webots_multi_world.py').read_text()
        self.assertIn('softbank/nao/protos/Nao.proto', builder)

        webgl = (ROOT / 'web_ui/webgl-world.js').read_text()
        for marker in (
            'function hexapodJointTransform',
            "var legName=(side>0?'l':'r')+(leg===0?'f':leg===1?'m':'r')",
            "legName+'_coxa'", "legName+'_femur'", "legName+'_tibia'",
            'geometry(this.profile.parts,this.anatomy,robot.actuators,this.profile.kind',
        ):
            self.assertIn(marker, webgl)

    def test_spatial_sensor_behaviour_and_retina_history(self):
        subprocess.run(['node', str(ROOT/'scripts/qa/test_simulator_sensors.cjs')],cwd=ROOT,check=True)

    def test_webots_generators_use_shared_habitats_and_do_not_mutate_configs(self):
        import build_webots_celegans_assets as worm
        import build_webots_drosophila_assets as fly
        import build_webots_zebrafish_assets as fish
        import build_webots_multi_world as multi
        with tempfile.TemporaryDirectory() as folder:
            path=Path(folder)/'worm.wbt'; worm.generate_world(path)
            self.assertIn('nm_agar_bacterial_lawn_0', path.read_text())
            path=Path(folder)/'fly.wbt'
            fly.generate_world(path,ROOT/'webots_world/protos/DrosophilaBancRobot.proto',ROOT/'webots_world/protos/DrosophilaFafbRobot.proto','DrosophilaBancRobot','DrosophilaFafbRobot','banc_test','fafb_test')
            text=path.read_text()
            self.assertIn('NM_BRAINS=banc_test',text);self.assertIn('NM_BRAINS=fafb_test',text)
            self.assertIn('nm_orchard_leaf_0_0',text)
            self.assertIn('nm_stream_prey_0',fish.build_world())
            self.assertIn('nm_terrain_graded_step_0',multi.webots_habitats([('HexapodRobot','hex','hex_0',.19,'hexapod')],[(0,0)]))

    def test_regenerated_robot_definitions_match_sources(self):
        import build_webots_celegans_assets as worm
        import build_webots_drosophila_assets as fly
        import build_webots_zebrafish_assets as fish
        with tempfile.TemporaryDirectory() as folder:
            path=Path(folder)/'worm.proto'
            p=next(p for p in self.catalogue['profiles'] if p['id']=='celegans')
            labels=[name.split('_',3)[-1] for name in p['output_names']]
            worm.generate_proto(labels,path,'../../network_celegans.json','../configs/config_celegans_webots.json')
            self.assertEqual(path.read_text(),(ROOT/'webots_world/protos/CelegansRobot.proto').read_text())
            for name,kind in [('DrosophilaBancRobot','drosophila_banc'),('DrosophilaFafbRobot','drosophila_fafb'),('DrosophilaRobot','drosophila')]:
                data=json.loads((ROOT/f'webots_world/configs/config_{kind}_webots.io_alignment.json').read_text())
                labels=[v['connectome_node_id'] for v in data['output_channels']]
                path=Path(folder)/(name+'.proto')
                fly.generate_proto(labels,path,f'../../network_{kind}.json',f'../configs/config_{kind}_webots.json',proto_name=name,brain_id='default',default_robot_name=kind+'_robot',include_compound_eyes=True,eye_camera_width=32,eye_camera_height=24)
                self.assertEqual(path.read_text(),(ROOT/f'webots_world/protos/{name}.proto').read_text())
            self.assertEqual(fish.build_proto(),(ROOT/'webots_world/protos/ZebrafishRobot.proto').read_text())

if __name__=='__main__': unittest.main()
