# Licensing scope and exceptions

Original source owned by masterkiga or NEURALMIMICRY LTD is released under the
standard MIT License in LICENSE. Copyright notices retain the actual holders;
this licensing change is not an assignment. The first-party Unreal adapter
notices are MIT, not an additional licence for Unreal Engine.

- `third_party/` retains its upstream OpenCV, rdma-core/ibverbs and component terms.
- `examples/Makefile` retains Cyberbotics' Apache-2.0 copyright and permission notice.
- `sim/minecraft/` retains its existing MIT notice for 2026 AARNN contributors.
  Gradle wrappers, Minecraft/Fabric APIs and separately installed game runtimes
  retain their own terms; no engine or game-binary grant is made here.
- The original helpers/configuration in `.agent/robot-expansion/` and
  `aarnn-lec-crow-agent-pack/`, original crow/UGOT procedural profiles, and
  neural-size configuration are MIT-covered by the exact paths in REUSE.toml.
  Assessment/operational names do not create a first-party licence exception.
- Copied Galbot/UGOT assets and genuinely OEM-derived geometry/records retain
  their actual Apache-2.0 or upstream MIT terms, copyright notices and NOTICE
  references. This does not claim ownership of external geometry or override
  any actual confidential information or contractual rights.
- Reviewed original AARNN macros, schematics and exports in `fpaa/kicad/` are
  MIT-covered by their adjacent `.license` sidecars. Separately supplied
  external symbol libraries retain their own terms; no ownership is invented.
  The exact REUSE annotations remain effective when the named original
  generated source is regenerated; retain REUSE.toml and the licence texts.
- `webots_world/protos/meshes/drosophila_melanogaster/` OBJ meshes whose
  `.license` sidecars name Apache-2.0 are modified NeuroMechFly v2 meshes
  (Copyright 2023-2026 The NeuroMechFly v2 Authors, via flygym) and retain
  Apache-2.0; LICENSE and NOTICE in that directory apply. The generated
  `DrosophilaMelanogaster.proto` and `body_spec.json` embed values derived from
  the NeuroMechFly rigging and are `MIT AND Apache-2.0`. The procedural textures
  and the bristle, hair, claw, pulvillus, ocellus and arista-branch meshes are
  original MIT work of `tools/drosophila-body`.
- `data/chem/door/` holds fruit-fly odour-response tables derived from DoOR.data
  2.0 (Daniel Münch, C. Giovanni Galizia, Shouwen Ma, Martin Strauch and Anja
  Nissler; doi:10.1038/srep21841) and is licensed under CC BY-SA 4.0
  (`LICENSES/CC-BY-SA-4.0.txt`; the changes made are listed in
  `data/chem/door/SOURCE.md`). ShareAlike covers those data files and works
  derived from them. It does not cover the code that reads them, which is MIT,
  nor the other files in `data/chem/`, which are MIT. DoOR.functions (GPL-3) is
  neither included nor used.
- Images, media, data, SDKs and installed runtime engines are not relicensed by
  this source-code rollout. Existing asset and dependency notices apply.
- Tracked compiler/build output, lockfiles and caches are not edited. Original
  checked-in generated source outside the exceptions is covered by adjacent
  `.license` sidecars; retain those sidecars when regenerating the source.
