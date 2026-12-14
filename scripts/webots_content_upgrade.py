#!/usr/bin/env python3
# SPDX-FileCopyrightText: masterkiga
# SPDX-License-Identifier: MIT
#
# Licensed under the MIT License. See LICENSE in the project root.
"""Upgrade Webots world, PROTO and project files to Webots R2027a, or check them.

Two Webots changes after R2025a alter what an unchanged file loads or renders:

* Transform to Pose (cyberbotics/webots#7065). Every release from R2023b to
  R2025a replaced a default-scale Transform with a Pose at load time. Files
  whose header declares R2025b or later keep the Transform, and a Transform may
  not hold a Solid, device, joint or light. So a bare header bump would drop
  robot bodies and sensors. This tool makes the old conversion explicit, using
  the same rule as Webots R2025a
  (WbVrmlNodeUtilities::transformBackwardCompatibility): a Transform becomes a
  Pose unless its own fields set a scale other than 1 1 1.
* PBR light response (cyberbotics/webots#7036). Up to R2025a the diffuse term
  of a PBRAppearance was multiplied by the light intensity twice, so it grew
  with intensity squared; it is now linear. With --retune-lights a light whose
  intensity was I under R2025a is given I*I, which leaves every PBR diffuse
  value the camera sees unchanged (see PBR_LIGHT_MAPPING below).

The tool also bumps the file header and the EXTERNPROTO and asset URLs that
point at an upstream Webots release.

  python3 scripts/webots_content_upgrade.py FILE...                  # rewrite
  python3 scripts/webots_content_upgrade.py --retune-lights FILE...  # also lights
  python3 scripts/webots_content_upgrade.py --check FILE...          # verify
"""

from __future__ import annotations

import argparse
import re
import struct
import sys
from dataclasses import dataclass
from pathlib import Path

TARGET = "R2027a"
# Default-scale Transforms are converted only in files declaring an older
# release than this one (WbVrmlNodeUtilities.cpp, R2027a).
CONVERSION_CUTOFF = (2025, 1)

PBR_LIGHT_MAPPING = """\
Webots R2025a lit a PBRAppearance with
    diffuse = NdotL * colour * (1 - F) * base * I * I + NdotL * colour * specular * I
and R2025b or later with
    diffuse = NdotL * colour * (1 - F) * base * I     + NdotL * colour * specular * I
(resources/wren/shaders/pbr.frag, cyberbotics/webots#7036). Setting the new
intensity to the square of the old one keeps the diffuse term, which dominates
our rough dielectric materials, identical:
    I_R2027a = I_R2025a ** 2
The specular term then scales by I_R2025a (dimmer below 1, brighter above).
Image-based (TexturedBackground) and emissive light are unchanged, so they need
no retune. TexturedBackgroundLight multiplies a per-texture base intensity B by
its luminosity L, so it keeps its rendering with L_R2027a = B * L_R2025a ** 2.
Intensities 0 and 1 are unchanged.
"""

# Base DirectionalLight intensity per TexturedBackgroundLight texture (R2027a
# projects/objects/backgrounds/protos/TexturedBackgroundLight.proto).
# Textures not listed use 1; "factory", "entrance_hall" and
# "noon_building_overcast" switch the light off, so they need no retune.
TEXTURED_BACKGROUND_LIGHT_BASE = {
    "dawn_cloudy_empty": 0.8, "dusk": 0.5, "empty_office": 0.05, "morning_cloudy_empty": 0.9,
    "mountains": 2.7, "music_hall": 0.5, "noon_cloudy_countryside": 3.0, "noon_cloudy_mountains": 0.9,
    "noon_cloudy_village": 3.0, "noon_park_empty": 3.5, "noon_stormy_empty": 0.8, "stadium": 2.9,
    "stadium_dry": 2.9, "twilight_cloudy_empty": 1.8,
}

# Strings for the generators, so a regenerated file matches an upgraded one.
WORLD_HEADER = f"#VRML_SIM {TARGET} utf8"
UPSTREAM_ASSETS = f"https://raw.githubusercontent.com/cyberbotics/webots/{TARGET}"

HEADER = re.compile(r"\A#VRML_SIM R(\d{4})([a-z]) utf8")
PROJECT_HEADER = re.compile(r"\AWebots Project File version R(\d{4})([a-z])")
UPSTREAM_URL = re.compile(r"(https://raw\.githubusercontent\.com/cyberbotics/webots/)R\d{4}[a-z](/)")
LIGHT_NODES = {"DirectionalLight", "PointLight", "SpotLight"}


@dataclass
class Token:
    start: int
    end: int
    text: str


def version(text: str) -> tuple[int, int] | None:
    match = HEADER.match(text) or PROJECT_HEADER.match(text)
    return (int(match.group(1)), ord(match.group(2)) - ord("a")) if match else None


def tokenize(text: str) -> list[Token]:
    """Split like WbTokenizer: commas are blanks, '#' starts a comment."""
    tokens: list[Token] = []
    i, n = 0, len(text)
    while i < n:
        c = text[i]
        if c.isspace() or c == ",":
            i += 1
        elif c == "#":
            newline = text.find("\n", i)
            i = n if newline < 0 else newline
        elif c == '"':
            j = i + 1
            while j < n and text[j] != '"':
                if text[j] == "\n":
                    raise ValueError(f"unclosed string at offset {i}")
                j += 2 if text[j] == "\\" else 1
            tokens.append(Token(i, j + 1, text[i:j + 1]))
            i = j + 1
        elif text.startswith("%<", i):
            raise ValueError("PROTO template statements are not supported")
        elif c in "{}[]":
            tokens.append(Token(i, i + 1, c))
            i += 1
        else:
            j = i + 1
            while j < n and not (text[j].isspace() or text[j] in ",{}[]#"):
                j += 1
            tokens.append(Token(i, j, text[i:j]))
            i = j
    return tokens


def as_float32(word: str) -> float:
    """QString::toFloat: 0 for anything that is not a number."""
    try:
        return struct.unpack("<f", struct.pack("<f", float(word)))[0]
    except (OverflowError, ValueError):
        return 0.0


def default_scale_transform(tokens: list[Token], index: int) -> tuple[bool, tuple[int, int] | None]:
    """Webots R2025a's test for the Transform at tokens[index].

    Returns whether it was converted to a Pose and, if it names its scale,
    the token range of that scale field. Mirrors the C++ token walk exactly,
    including its handling of `children IS ...`.
    """
    in_children = False
    depth = 0
    j = index + 1
    while j < len(tokens):
        word = tokens[j].text
        j += 1
        if in_children:
            if word == "[":
                depth += 1
            elif word == "]":
                depth -= 1
                if depth == 0:
                    in_children = False
        elif word == "children":
            in_children = True
        elif word == "scale":
            if any(as_float32(t.text) != 1.0 for t in tokens[j:j + 3]):
                return False, None
            return True, (j - 1, j + 3)
        elif word == "}":
            break
    return True, None


def convertible_transforms(tokens: list[Token]) -> list[tuple[int, tuple[int, int] | None]]:
    found = []
    for i, token in enumerate(tokens):
        if token.text != "Transform" or i + 1 >= len(tokens) or tokens[i + 1].text != "{":
            continue
        if i and tokens[i - 1].text in ("DEF", "USE", "PROTO", "EXTERNPROTO"):
            continue
        converted, scale = default_scale_transform(tokens, i)
        if converted:
            found.append((i, scale))
    return found


def delete_span(text: str, start: int, end: int) -> tuple[int, int]:
    """Widen [start, end) so removing it leaves tidy whitespace."""
    line_start = text.rfind("\n", 0, start) + 1
    line_end = text.find("\n", end)
    line_end = len(text) if line_end < 0 else line_end
    if not text[line_start:start].strip() and not text[end:line_end].strip():
        return line_start, min(line_end + 1, len(text))
    while end < len(text) and text[end] in " \t":
        end += 1
    return start, end


def format_number(value: float) -> str:
    text = f"{value:.6f}".rstrip("0").rstrip(".")
    return text if text not in ("", "-0") else "0"


def light_intensity(r2025a_intensity: float) -> str:
    """Intensity to write for a light tuned on R2025a (PBR_LIGHT_MAPPING)."""
    return format_number(r2025a_intensity * r2025a_intensity)


def background_luminosity(texture: str, r2025a_luminosity: float) -> str:
    """TexturedBackgroundLight luminosity for one tuned on R2025a."""
    base = TEXTURED_BACKGROUND_LIGHT_BASE.get(texture, 1.0)
    return format_number(base * r2025a_luminosity * r2025a_luminosity)


def field_value(tokens: list[Token], node: int, name: str) -> tuple[int | None, int]:
    """Index of `name`'s value among the node's own fields, and the node's end."""
    depth = 0
    j = node + 2
    found = None
    while j < len(tokens):
        word = tokens[j].text
        if word in "{[":
            depth += 1
        elif word in "}]":
            if depth == 0:
                return found, j
            depth -= 1
        elif depth == 0 and word == name and found is None:
            found = j + 1
        j += 1
    return found, j


def light_edits(text: str, tokens: list[Token]) -> list[tuple[int, int, str]]:
    edits = []
    for i, token in enumerate(tokens):
        if i + 1 >= len(tokens) or tokens[i + 1].text != "{":
            continue
        if token.text in LIGHT_NODES:
            value, end = field_value(tokens, i, "intensity")
            if value is None or not re.fullmatch(r"[-+0-9.eE]+", tokens[value].text):
                continue  # default intensity 1 renders the same; IS fields are set by the user
            if float(tokens[value].text) in (0.0, 1.0):
                continue
            edits.append((tokens[value].start, tokens[value].end, light_intensity(float(tokens[value].text))))
        elif token.text == "TexturedBackgroundLight":
            value, _ = field_value(tokens, i, "luminosity")
            texture, _ = field_value(tokens, i, "texture")
            name = tokens[texture].text.strip('"') if texture is not None else "mountains"
            new = background_luminosity(name, float(tokens[value].text) if value is not None else 1.0)
            if value is not None:
                edits.append((tokens[value].start, tokens[value].end, new))
            else:
                close = field_value(tokens, i, "luminosity")[1]
                edits.append((tokens[close].start, tokens[close].start, f"luminosity {new} "))
    return edits


def upgrade(text: str, retune_lights: bool = False) -> tuple[str, dict[str, int]]:
    stats = {"pose": 0, "scale_dropped": 0, "lights": 0, "urls": 0, "header": 0}
    declared = version(text)
    edits: list[tuple[int, int, str]] = []
    if PROJECT_HEADER.match(text):
        tokens: list[Token] = []
    else:
        tokens = tokenize(text)
    if declared is not None and declared < CONVERSION_CUTOFF:
        for index, scale in convertible_transforms(tokens):
            token = tokens[index]
            edits.append((token.start, token.end, "Pose"))
            stats["pose"] += 1
            if scale is not None:
                start, end = delete_span(text, tokens[scale[0]].start, tokens[scale[1] - 1].end)
                edits.append((start, end, ""))
                stats["scale_dropped"] += 1
    # Only content written for R2025a lighting is retuned, so a second run (or
    # a file already at R2025b or later) keeps its intensities.
    if retune_lights and declared is not None and declared < CONVERSION_CUTOFF:
        light = light_edits(text, tokens)
        edits.extend(light)
        stats["lights"] = len(light)
    for start, end, replacement in sorted(edits, reverse=True):
        text = text[:start] + replacement + text[end:]
    if declared is not None and declared < (int(TARGET[1:5]), ord(TARGET[5]) - ord("a")):
        text = HEADER.sub(f"#VRML_SIM {TARGET} utf8", text, count=1)
        text = PROJECT_HEADER.sub(f"Webots Project File version {TARGET}", text, count=1)
        stats["header"] = 1
    stats["urls"] = sum(f"/{TARGET}/" not in m.group(0) for m in UPSTREAM_URL.finditer(text))
    text = UPSTREAM_URL.sub(rf"\g<1>{TARGET}\g<2>", text)
    return text, stats


def problems(text: str) -> list[str]:
    found = []
    declared = version(text)
    if declared is None:
        found.append("no Webots header")
    elif declared != (int(TARGET[1:5]), ord(TARGET[5]) - ord("a")):
        found.append(f"header is not {TARGET}")
    for match in UPSTREAM_URL.finditer(text):
        if f"/{TARGET}/" not in match.group(0):
            found.append(f"upstream URL not on {TARGET}: {match.group(0)}")
    if not PROJECT_HEADER.match(text):
        tokens = tokenize(text)
        for index, _ in convertible_transforms(tokens):
            line = text.count("\n", 0, tokens[index].start) + 1
            found.append(f"line {line}: default-scale Transform (use a Pose)")
        for i, token in enumerate(tokens):
            if token.text == "Pose" and i + 1 < len(tokens) and tokens[i + 1].text == "{":
                if field_value(tokens, i, "scale")[0] is not None:
                    line = text.count("\n", 0, token.start) + 1
                    found.append(f"line {line}: Pose has no scale field")
    return found


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("files", nargs="+", type=Path, help=".wbt, .proto or .wbproj files")
    parser.add_argument("--check", action="store_true", help=f"fail unless every file is already on {TARGET}")
    parser.add_argument("--retune-lights", action="store_true",
                        help="square light intensities (PBR mapping; see --mapping)")
    parser.add_argument("--mapping", action="store_true", help="print the light mapping and exit")
    if "--mapping" in sys.argv[1:]:
        print(PBR_LIGHT_MAPPING, end="")
        return 0
    args = parser.parse_args()
    failed = 0
    for path in args.files:
        text = path.read_text(encoding="utf-8")
        if args.check:
            for problem in problems(text):
                print(f"{path}: {problem}")
                failed += 1
            continue
        new, stats = upgrade(text, args.retune_lights)
        if new != text:
            path.write_text(new, encoding="utf-8")
        summary = ", ".join(f"{key}={value}" for key, value in stats.items() if value)
        print(f"{path}: {summary or 'unchanged'}")
    if args.check:
        print(f"{len(args.files)} files checked, {failed} problems")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
