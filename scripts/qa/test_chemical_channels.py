#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Checks configs/chemical_channels.json against the IO contracts.

Every chemical channel of every contract has an entry, every entry names a
real channel with a known modality, and a channel gets the same tag from its
name alone as from its full contract entry.
Run: python3 scripts/qa/test_chemical_channels.py
"""
import json
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from aarnn_circuit import chemical_channel_modalities, sensory_modality  # noqa: E402

CONTRACTS = ROOT / "sim/content/embodiments/generated"
CHEMICAL = re.compile(r"taste|gustat|chem|odou?r|olfact")
MODALITIES = {"light", "heat", "food", "noxious", "energy", "other"}


def chemical_sensors():
    """(contract, sensor) for each chemical channel of the IO contracts."""
    for path in sorted(CONTRACTS.glob("*.json")):
        io = json.loads(path.read_text(encoding="utf-8")).get("io")
        for sensor in (io or {}).get("sensors", []) if isinstance(io, dict) else []:
            if CHEMICAL.search(sensor["name"]):
                yield path.name, sensor


class ChemicalChannels(unittest.TestCase):
    def test_every_contract_channel_has_an_entry(self):
        table = chemical_channel_modalities()
        found = {s["name"]: c for c, s in chemical_sensors()}
        self.assertTrue(found)
        self.assertEqual(sorted(set(found) - set(table)), [])
        self.assertEqual(sorted(set(table) - set(found)), [])
        self.assertLessEqual(set(table.values()), MODALITIES)

    def test_the_name_alone_gives_the_contract_tag(self):
        for contract, sensor in chemical_sensors():
            with self.subTest(contract=contract, sensor=sensor["name"]):
                self.assertEqual(sensory_modality({"name": sensor["name"]}), sensory_modality(sensor))

    def test_the_contract_mode_agrees(self):
        want = {"attractant": "food", "repellent": "noxious"}
        for contract, sensor in chemical_sensors():
            mode = str(sensor.get("mode", "")).split("_")[0]
            if mode in want:
                with self.subTest(contract=contract, sensor=sensor["name"]):
                    self.assertEqual(sensory_modality(sensor), want[mode])

    def test_a_chemical_word_alone_is_not_food(self):
        for name in ("taste_left", "odour_front", "gustatory", "olfactory_bulb"):
            self.assertEqual(sensory_modality({"name": name}), "other")


if __name__ == "__main__":
    unittest.main()
