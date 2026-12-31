# Physics viewers: Unity and Unreal render what Webots and MuJoCo simulate

Status: design and implementation plan only. Nothing here is implemented.

Owner decision (15 Dec 2026): "yes, make Unity and Unreal viewers of the physics". Unity and Unreal stop simulating robots. They render robots that Webots or native MuJoCo simulate, and they let people or agents drive them, as Minecraft's physics-service mode already does with native MuJoCo. "Every robot in every environment" now means *visible and drivable everywhere, simulated by Webots or MuJoCo*.

Sources read for this document:

- aarnn_rust `origin/main` 311f3245;
- simulation_environment `origin/main` 944def7;
- swarmhpc `origin/main` 85475b74;
- customers `origin/main` (service catalogue and access levels);
- the simulator parity audit of 15 Dec 2026 (session scratchpad, not in a repository).

Line numbers refer to those commits. Nothing was built or run for this document. The digest comparison in §2.6 was a small Python check over `git show` output.

---

## 0. Summary

**Recommended architecture.**

1. **One engine-neutral, read-only state stream, `nmview` v1.**
   - Protobuf messages over WebSocket; meshes and textures fetched over HTTP by content hash.
   - The scene comes from the model that the physics owner actually loaded.
   - Frames carry quantised transforms and visual states at a viewer rate (default 30 Hz). That rate is independent of the physics step (2 ms in MuJoCo, 8 ms in Webots).
2. **Two source adapters, both in Rust.**
   - **MuJoCo:** inside `aarnn-physics-service`, the service Minecraft already uses. The scene is exported from the loaded `mjModel` and annotated from the embodiment record. Poses are published latest-wins, so the physics thread never waits for a viewer.
   - **Webots:** a read-only W3D client of the dphys merger, which already presents one coherent world with ownership resolved and ghosts removed. Nothing new runs inside Webots for viewing.
3. **One viewer gateway** (Rust, k3s, internal only). It holds the world directory, checks Customers `service_access`, fans out to viewers through bounded latest-wins queues, and owns interest sets, rate limits, driving leases and the audit log.
4. **One Rust client core behind a C ABI** (`aarnn-viewer-ffi`), following the conventions of the existing `aarnn-embodiment-ffi`.
   - Thin wrappers do rendering, input and UI only: C# over P/Invoke for Unity, a C++ plugin for Unreal.
   - A Rust reference viewer (`aarnn-viewer`) proves the stream without any editor: CLI dump/check/stats/record/replay, CPU rendering to PNG, and an egui window.
5. **Driving acts on the world, never on the brain.**
   - Intents (push a toy, steer the rover or the NPC teacher, place food, teleoperate a body with no brain) are applied by the physics owner's own world logic at a physics boundary.
   - Brain-bound bodies, including the shared NAO, accept no intents at all.
   - The shared fleet world stays observe-only until the owner enables specific interactions.
6. **Retire the Unity and Unreal physics.** Hand-written actors, native rigid-body factories, Chaos energy lanes and rigid graphs lose their purpose. Freeze them now, mark them retired once the viewer reaches visibility parity, and delete them one release later.

**Effort**, in agent-days:

| Milestone | Effort |
|---|---|
| Every Webots and MuJoCo robot visible in the reference viewer and Unreal, internal only | 31–46 |
| Plus Unity, without an Editor | +6–9 (+3–5 once an Editor exists) |
| Plus driving | +8–12 |
| Plus retirement | +3–5 |
| Total, including optional visual events | 52–80 |

**Main risks:**
- W3D is a Webots-internal format.
- A W3D client that connects while Webots is loading crashes it.
- The MuJoCo service's snapshot mutex couples readers to the physics thread.
- Licences: Unity, and distributing an Unreal viewer to customers.

---

## 1. Decision, scope and invariants

**In scope:**
- a viewer stream and its adapters for Webots and native MuJoCo;
- a driving channel back into those engines;
- Unity and Unreal clients;
- a Rust reference viewer;
- deployment inside the estate;
- retiring the Unity and Unreal physics paths.

**Out of scope:**
- porting physics into any engine;
- closing the record parity gaps G1–G13 from the audit (the viewer no longer depends on them, see F5);
- audio streaming;
- public go-live.

**Invariants.** Every one of these is testable, and §8 lists the tests.

| # | Invariant |
|---|---|
| V1 | **One authority.** Each body has exactly one physics owner, Webots or MuJoCo. Viewers have no physics. They never step, pause, clock or lock-step a world. |
| V2 | **Read-only by construction.** The viewing path has no route to a brain. Gateways and clients hold no AER client, no AARNN control-API credential and no binding. Interpolation and projection in a client never become sensed state. `physics-view.js` and `PhysicsViewer.java` already state this rule. |
| V3 | **No viewer artefacts in the simulated scene.** Markers, highlights and cameras exist only in clients, because robot cameras render the simulated scene. |
| V4 | **Never block.** Physics threads publish latest-wins and never wait for a reader. Every queue towards a viewer is bounded and coalesces. A stalled viewer costs the source nothing. Loading a scene or assets in a client changes nothing on the server. |
| V5 | **Drive the world, not the brain.** An intent becomes an in-world physical event, applied by the physics owner at a step boundary. No intent writes neuron inputs, sensory frames, AER, motor outputs, or the state of a brain-bound body. |
| V6 | **Physics unchanged.** No viewer feature changes a timestep, solver, contact parameter or body model. Driving only moves objects that a world already declares. |
| V7 | **Estate auth.** Viewing needs `observe`; driving needs `use` or `control`. Customers tokens stop at the gateway; physics owners only ever see an internal service credential. |
| V8 | **Private until reviewed.** No public ingress, DNS or edge-proxy route until the owner has reviewed it. |

---

## 2. What exists today

### 2.1 The native MuJoCo physics service

`adapters/mujoco/src/service.rs` builds the binary `aarnn-physics-service` (feature `service`).

**Process model:**
- One profile per process (`--profile`; model `sim/content/embodiments/generated/<id>.xml`).
- One physics-owner thread alone owns MuJoCo and AER (`physics_owner`, :199).

**Security:**
- Loopback only (`TcpListener::bind(LOCALHOST)`, :456).
- One bearer token from a 0600 file. The handler hashes it with SHA-256 and compares in constant time (`authorised`, :65).

**Routes** (:438–453):
- `/model` returns the record JSON;
- `/state`;
- `/command`: pause, resume, step, reset, arm, obstacle, collision_set, checkpoint, measure, restore;
- `/stop`;
- the WebGL page.

**Commands:**
- They pass through a bounded queue (32 entries, 16 in-flight permits).
- They are applied at a step boundary after model-digest and reset-epoch checks (:229–238).
- The reply is "applied", "conflict" or "outcome unknown; read state before retry" (:140).

**Snapshots:**
- Every 2 ms step, the physics thread builds a `serde_json` snapshot holding every body pose and stores it in an `Arc<Mutex<Value>>` (:339).
- `/state` clones the snapshot under the same mutex (:91).

**World-edit hooks:**
- `mirror_model` (:175) appends 32 mocap voxel boxes to a sibling MJCF, for the Minecraft collision mirror.
- `Physics::poses()` (`native.rs:773`) returns world `xpos`/`xquat` for every named body.
- `set_mocap_pose` (:787) and `place_voxel` (:821) move mocap bodies and voxels.
- `npc_actor.rs` adds a kinematic NPC teacher from a script (`NM_MUJOCO_NPC_ACTOR`).

### 2.2 The two clients of that service

These clients are the "physics-service mode" that this design generalises.

**Minecraft Java** (`PhysicsSession.java`, `PhysicsViewer.java`):
- Polls `/state` once per server tick (at most 20 Hz), with one request in flight.
- Pins the model and IO digests and detects stale epochs.
- Requests an emergency stop on any fault.
- Renders bounding-box `BlockDisplay` entities at body poses.
- Mirrors up to 32 full blocks into the service through pause → collision_set → resume.
- Accepts only a loopback literal origin (`PhysicsSession.java:53`).

Bedrock reaches the same service through server-admin modules.

**Browser** (`web_ui/physics-view.js`, served by the service itself):
- Polls `/state` every 100 ms (:25).
- Draws record geoms as boxes, cylinders and spheres. Meshes are drawn as boxes (`webgl-world.js:259`).

**Limits of this mode:**
- JSON polling;
- about 150–200 bytes per body per poll;
- approximate geometry;
- one world per connection;
- a credential that has to stay on loopback.

### 2.3 Webots W3D and the dphys merger

**The W3D stream.** Webots streams a world as W3D over WebSocket. Message types:
- `model:` carries the whole scene as X3D XML, with node IDs `n<id>`;
- `application/json:` carries field updates, `{"time":…,"updates":[{"id":…,"translation":"x y z","rotation":"x y z a",…}],"labels":…}`;
- `node:<parent>:<nodes>…</nodes>` adds nodes;
- `delete:<id>` removes them;
- assets are served over plain HTTP.

**Pausing.** A plain `w3d` subscription lets Webots pause the world when that viewer's timeout expires; `w3d;broadcast` does not. The shared world's 4.5-hour freeze on 6 Dec was caused by a viewer's `pause`.

**The merger** (`simulation_environment/scripts/dphys/w3d_merger.py`):
- subscribes to every worker with `w3d;broadcast` (:108);
- takes the scenery and NPCs from w0, and each robot or prop from the worker that owns it;
- renumbers worker k's IDs by adding k × 1,000,000 (:35);
- drops `NM_GHOST_*` avatars;
- keeps a field cache, so a late joiner gets the current state (:276);
- sends `model:` plus the cached state when a viewer joins;
- drops every viewer control message (:313);
- proxies asset GETs to the world host (:318–327).

**Deployment** (swarmhpc `webots_distributed_physics`):
- Runs coordinator, merger and workers in rootless Podman, with an nftables allow list.
- Off by default. Its parallel-run ports put the merger on 47492; production would use 47392.
- The production world is still the single-instance `nm-webots-shared-world` on gpu-a:1234. It is streamed through the k8s `webots` namespace to webots.neuralmimicry.ai.

**`webots_service`** (Flask) serves the browser `webots-view`. It requires `service_access["webots"]` at `use` or above (`app.py:632`).

### 2.4 Unity and Unreal today

| | Unity (`sim/unity`) | Unreal (`sim/unreal`) |
|---|---|---|
| Size and age | 18 C# files, about 5.7 k lines; last touched 23–27 Nov | module `NmAerBridge`, about 8.4 k lines; last touched 23–27 Nov |
| Evidence | never run; no Editor on any host | built in Sep–Oct; evidence from 23 Oct; Chaos passive energy fails 20 of 28 profiles |
| Physics | hand-written actors for six legacy profiles; native factory `EmbodimentFactory.cs`, calling `Physics.Simulate(.002f)` (:718) | hand-written actors for six legacy profiles; native factory `NmEmbodimentWorld.cpp`, calling `SetSimulatePhysics` (:632) |
| Graph check | `nm_embodiment_verify_graph` through P/Invoke (:175) | the same ABI, loaded with `GetDllHandle` (:117, :573) |
| Brain I/O | own AER client and output decoder | own AER client and output decoder |
| Other | typed NAO chat through the NAO social proxy | the same |

Installed locally: UE 5.8 at `~/Developer/Engine` (the launchers' default `UE_ENGINE`) and UE 5.2 at `~/Developer/Unreal`. There is no Unity Editor.

### 2.5 Isaac, for comparison

Isaac is a physics owner: PhysX through USD, using the same Rust ABI through ctypes. It has been dormant since 22 Nov. Like Webots and MuJoCo it owns its bodies, so it could feed `nmview` through the same source interface (scene from the USD stage, poses from PhysX). Nothing in this plan depends on it.

### 2.6 Findings that shape the design

**F1. The rigid graphs are stale for all 28 profiles, not just a few.**
- On `origin/main`, every graph's `model_digest` differs from its record's `digest`.
- 22 of the 28 also differ in `io_digest`. The six that match on I/O only are crow, botinkit_omni, the two cofe and the two xbot profiles.
- `nm_embodiment_verify_graph` rejects either mismatch (`crates/aarnn-embodiment-ffi/src/lib.rs:142`). Both native factories would therefore refuse every body today. This is inferred, not executed.
- The graphs and records were last written together in 436206a2 (27 Nov). Since `embodiment_graph.py` copies the record digests at generation time, the graphs were evidently generated from earlier records.
- Under this design no viewer reads a rigid graph (§7.2).

**F2. The MuJoCo service couples readers to the physics thread.**
- One `std::sync::Mutex` is shared between the physics thread's write every step (:339) and every `/state` read (:91).
- The physics thread also builds a full JSON snapshot every 2 ms, whether anyone reads it or not.
- Viewing load can therefore delay physics steps: slightly today, more as viewers multiply.
- `nmview` must not reuse this path, and `/state` should later be served from the same latest-wins frame.

**F3. The merger's asset proxy blocks its event loop.**
- `Merger.http` (:318–327) is a synchronous `urllib` call, registered as `process_request` (:392), so it runs on the event loop.
- One slow asset fetch stalls every viewer's updates and the coordinator link.
- The adapter must fetch each asset once and cache it by hash. The merger should move the fetch off the loop (a small simulation_environment fix).

**F4. Connecting to a loading Webots crashes it.**
- A W3D client that connects while Webots is still loading its world crashes `webots-bin` (merger docstring, :88).
- The merger waits for the coordinator's ready list only when it is started with `--coordinator` (:389).
- A direct client, or a single-source merger, has no such gate. Any adapter needs its own readiness gate.

**F5. Each engine has bodies the other lacks.**
- The Webots-only bodies (bio flies, NAO+, the play area, wildlife) are not in the embodiment record.
- The MuJoCo-only bodies (crow, the 22 archetypes, worm v2 I/O, `needs-v1`) are not in the fleet world.
- Taking each scene from its own physics owner makes every robot visible without first closing gaps G1–G9.

**F6. Geometry is mostly primitives, but not all.**
- The records' geometry is mostly analytic primitives, but `galbot_g1_golf` has 227 mesh geoms.
- Today's viewers draw meshes as boxes.
- The loaded `mjModel` holds the mesh vertices, so the MuJoCo source should export meshes from the model, not from the record.

---

## 3. Architecture

```
 Webots: gpu-a world + dphys workers                    aarnn-physics-service (MuJoCo, one body per process)
   w0 … wN --W3D "w3d;broadcast"--> w3d_merger           physics thread --latest-wins--> pose frame (no lock wait)
                                       | W3D, read-only                                    |
                                       v                                                   v
                              [W3D adapter]                                   [nmview source, in-process]
                                        \                                                 /
                                         `--------- nmview v1 (internal) -----------------'
                                                              |
                                           aarnn-viewer-gateway (k3s, internal only)
                         directory · Customers service_access · fan-out · interest sets · rate limits
                         driving leases · audit · metrics · recording
                                                              |  nmview v1 over WebSocket + /v1/assets/<sha256>
             +-------------------+-------------------+--------+-----------+-------------------+
             |                   |                   |                    |                   |
     aarnn-viewer (Rust)   Unreal plugin (C++)   Unity package (C#)   browser (later:     agents (service
     CLI · egui · PNG      over the C ABI        over the C ABI       wasm core)          accounts, MCP)
                           \________ aarnn-viewer-core (Rust) through aarnn-viewer-ffi ________/

 Intents travel back: client -> gateway (auth, lease, rate limit, policy)
                                -> source -> physics owner's world logic
                                   (MuJoCo command queue | Webots ecology supervisor inbox)
```

### 3.1 Alternatives considered

| Option | Verdict | Why |
|---|---|---|
| Keep porting physics into Unity and Unreal | Rejected by the owner | No evidence; failing energy audits; bodies rescaled ×1.8–×15. |
| Pixel streaming (render in the cluster, send video, e.g. UE Pixel Streaming) | Rejected for now | Needs cluster GPUs, which Gail uses (gpu-a and gpu-b RTX 3060, llm-host). Costs megabits per viewer and fixes one look. State streaming lets each client render locally. |
| W3D everywhere (Unity and Unreal speak W3D; MuJoCo converted to W3D) | Rejected as the contract; kept as an input | W3D is Webots-internal: XML plus JSON text, floats as strings, IDs renumbered by the merger, and no versioning promise. |
| Off-the-shelf robotics viewers (Foxglove WebSocket with SceneUpdate/FrameTransform schemas; Rerun) | Optional sinks only | Good debug viewers. Neither gives a small embeddable client for Unity and Unreal with our auth, late-join, intent and lease semantics. Plan: record `nmview` to MCAP with the protobuf schema embedded, so standard MCAP tools can inspect captures; an optional Rerun exporter in `aarnn-viewer` for debugging. |
| gRPC (tonic is already in the tree) | Not for viewers | Fine between services, but browsers need gRPC-web. The estate ingress already carries WebSockets (the Webots stream). One protocol on every hop is simpler. |

---

## 4. The `nmview` stream (question 1)

### 4.1 Transport and framing

- **Messages.** WebSocket with subprotocol `nmview.v1`. Each binary frame holds one protobuf `Envelope`. Scene messages are chunked at 1 MiB or less.
- **Assets.** `GET /v1/assets/<sha256>`, immutable and zstd-compressed.
  - Meshes use a small binary layout: positions f32×3, oct-encoded normals i16×2, optional UVs f32×2, indices u32.
  - Textures (PNG or JPEG) pass through unchanged.
- **Authentication.**
  - Native clients send `Authorization: Bearer`.
  - Browsers exchange their session cookie for a short-lived, single-use ticket (`POST /v1/tickets`) and send it in the first message. A long-lived token never goes in a URL.
- **Versioning.** `Hello` carries the protocol version and capability flags. Unknown protobuf fields are ignored. A breaking change becomes subprotocol `nmview.v2`.

### 4.2 Conventions

- **Frame and units:** ENU, right-handed, Z up; metres and seconds; quaternions as w, x, y, z. Both sources already use these: the fleet world declares `coordinateSystem "ENU"`, and MuJoCo and the records use the same convention.
- **Engine conversions** happen in the client core:
  - Unity: (x, y, z) → (−y, z, x), with the matching quaternion mapping;
  - Unreal: (x, −y, z) × 100 cm.

  These are the mappings already in `EmbodimentFactory.cs:133–141` and `NmEmbodimentWorld.cpp:52–58`. They move into tested Rust.
- **Scale** is physics scale. The bio fly is Froude-scaled ×8 in Webots. Its entity carries `display_scale_hint = 1/8` for a true-size view, which only clients apply.

### 4.3 Scene description

A `Scene` contains:
- `scene_epoch`;
- `world`: id, title, engine, authority, time step, real-time target;
- `nodes`, `materials`, `meshes` (hash, bounds, counts), `textures`, `lights`, `entities`, `fields`.

**Node:**
- `node_id` (u32, stable within a world) and `stable_key` (string);
- `parent`, `entity`, rest transform;
- a `dynamic` flag, and the frame its dynamic transforms use (`parent` or `world`);
- visuals: each has a geometry (a primitive with size, or a mesh hash), a material, a local pose, a layer (`visual` or `collision`) and a shadow flag.

**Entity:**
- `id` and `name` (for example `AARNN_NETWORK_SHARED_SNN`, `nm_play_ball_red`, `crow_corvus_corone_0`);
- `kind`: robot, prop, npc, wildlife, scenery or mirror;
- `profile_id` or PROTO name;
- `brain_bound`;
- `drivable`, derived from policy;
- `controller_mode` where known;
- model and IO digests, or the source revision.

**Primitives** (box, sphere, capsule, cylinder, ellipsoid, plane, cone) are tessellated by the client core with one shared tessellation, so every engine looks the same.

**Fields** are analytic stimulus-field descriptors: kind, centre, radius, strength, falloff. They come from the record's `scene.cues`, objects and `needs` (habitat v3 odour, salt, temperature and light; `needs-v1` sources).

### 4.4 Where the scene comes from

**MuJoCo.**
- At start, walk the loaded `mjModel` once: body tree; geom type, size, pose, rgba, material, group and contype; mesh vertices and faces; textures.
- Annotate from the record: entity, profile, IO digest, cues and fields.
- Mark the 32 voxel bodies as `mirror` entities and the NPC actor as `npc`.
- Build this off the stepping loop and cache it as an `Arc<Scene>` per epoch. The epoch increments on reset, restore or model change.

**Webots.**
- Parse the W3D `model:` X3D with `quick-xml` (already in `Cargo.lock`).
- Any node with translation, rotation or scale becomes a scene node: Transform, Pose, Solid, Robot, and joint end-point solids.
- `Shape` plus its geometry and appearance become visuals:
  - geometries: Box, Sphere, Cylinder, Capsule, Cone, Plane, ElevationGrid, IndexedFaceSet, Mesh url;
  - appearance: PBRAppearance or Appearance (baseColor, roughness, metalness, emissiveColor, transparency, baseColorMap url).
- Lights are mapped. `USE`/`DEF` references resolve to shared mesh assets.
- Inline IndexedFaceSets become hashed mesh assets, so they are sent once and then cached.
- Entities follow the merger's rule (`AARNN_*` names and the `nm_play_*` props) plus the wildlife NPC names. Everything else is scenery.
- `node:` and `delete:` messages become `SceneDelta`s.

**Why not a Webots supervisor exporter for the scene.** An exporter would:
- need a controller slot in the production world and in every dphys worker;
- run inside the simulation step, on gpu-a, which is already below real time;
- re-solve ownership, which the merger already does.

The W3D route adds no work inside Webots. A small exporter is still the right tool for the few things W3D cannot carry (§4.6).

### 4.5 Frames

A `Frame` carries:
- `seq`, `scene_epoch`, `sim_time_us`, `source_wall_us`;
- `rtf`, an estimate of the real-time factor;
- packed transforms, material states, light states and events.

**Transform record** (about 19–21 bytes):
- node index delta (varint);
- position, 3 × f32;
- rotation in smallest-three form: 3 × i16 plus a 2-bit index.

**What is sent:**
- A node is sent only if it has moved past a per-entity threshold since it was last sent to that viewer. Defaults: 1e-4 × entity size, and 0.01°.
- A full `Keyframe` is sent on subscribe and optionally every 10 s, so clients can check themselves.

**Frames of reference.** MuJoCo poses are world-frame (`xpos`/`xquat`); W3D updates are parent-frame. Each node declares its frame, and the core resolves everything to world.

**Rate and detail.** Default 30 Hz; a client may ask for 5–60 Hz. Levels of detail:
- `full`;
- `articulated`: entity roots plus joint-driven nodes;
- `roots`.

### 4.6 Visual events

| Event | Webots source | MuJoCo source | Phase |
|---|---|---|---|
| LEDs, colour-changing props, lamp, dock glow | W3D material and light field updates (expected from the play area's colour changes and the NAO eye LEDs; to confirm on P0 captures) | geom rgba overrides, once MuJoCo bodies have LEDs (gap G5) | P4 / later |
| Labels | W3D `labels` | status strings | P4 |
| Body status (controller mode, disarmed, paused, energy, brain ID) | today only the NAO eye colour (blue exploring, amber Gail hold, red fallen); explicit status needs the small exporter | the existing `/state` fields | P2 |
| Discontinuities (reset, righting, handoff) | heuristic: a jump larger than v_max × Δt; explicit marks from the exporter later | reset epoch, restore, mocap jumps | P2 / P4 |
| Contact markers | optional supervisor exporter (`getContactPoints` for chosen robots) | `contact_force`, `contact_names` | P10 |
| Speaker activity (a meter, not audio) | a controller or supervisor side channel; W3D carries no sound | the acoustic proxy | P10 |
| Food, energy and stimulus fields | dock charge shows as a material change; fruit substances later (M3b) | `needs-v1` sources, caretaker, habitat v3 fields | P2 static, P10 live |
| What the brain sees (retina cells, ommatidia) | not in W3D; per-robot opt-in from the controller | small sensor vectors from `world.sensors()` | P10, owner decision |

Audio streaming is out of scope. A meter that shows speaker activity must never be added to the simulated scene (V3).

### 4.7 Timing and interpolation

- The client keeps a jitter buffer. It plays at `display_time = latest_sim_time − playout_delay` (default 100 ms, adaptive between 50 and 250 ms).
- Simulation time maps to wall time through a smoothed rate. A world running at 0.4× real time therefore plays smoothly at 0.4×, and the client says so.
- Positions interpolate linearly and rotations by normalised slerp between the two bracketing frames.
- Extrapolation stops after 100 ms and the pose holds. A `discontinuity` flag makes the node snap instead of interpolating.
- All of this is client-only and never flows back (V2).

### 4.8 Late join, reconnect and backpressure

- **Join:** `Hello` → `Scene` (assets by hash; hashes already cached are skipped) → `Keyframe` → `Frame`s.
- **Reconnect:** the client sends (`world_id`, `scene_epoch`, last `seq`).
  - Same epoch: the server sends a `Keyframe`.
  - New epoch: the server sends a full `Scene`.
  - Deltas are never stored, so they are never replayed.
- **Backpressure:**
  - Each viewer has a queue of about 8 frames. When it is full, frames coalesce (the latest transform per node wins) and a drop counter rises.
  - A viewer that stays behind for 10 s is asked to resubscribe at a lower rate or level of detail.
  - Sources publish latest-wins, so no queue ever reaches back to a physics thread.
- **Check:** a late joiner's reconstructed state at `seq` N must equal a continuous subscriber's state at N (test, §8).

### 4.9 Multiple worlds and robots, and the dphys merged view

**World directory.** The gateway lists:
- `webots/shared-fleet`: one coherent fleet world, through the merger;
- `mujoco/<instance>`: one per physics-service process;
- hosted-brain worlds, per tenant.

A session subscribes to one world. A client may open several sessions and lay worlds out side by side, labelled as separate worlds, so that no contact between them is implied.

**dphys handoffs.**
- The merger already shows each entity from exactly one worker, without ghosts.
- On a handoff it deletes the old subtree and adds the new one under renumbered IDs.
- The adapter gives every node a stable key: the entity name plus its structural path (child indices and DEF names). The re-added subtree maps back onto the same `node_id`s, so clients see no destroy/create and no pop.
- If the structure differs, for example after a PROTO regenerates, the adapter replaces the entity and flags a discontinuity.

**A future MuJoCo island** (audit Part 3) would join the same world as a second source, using the coordinator's ownership. This is out of scope until the island exists.

### 4.10 Bandwidth

Assumptions:
- `nmview`: about 20 bytes per changed node per frame;
- W3D JSON: about 80–100 bytes per updated node;
- today's `/state` JSON: about 150–200 bytes per body.

The fleet node count is an estimate; Phase 0 measures it.

| Case | Moving nodes | `nmview` at 30 Hz | W3D JSON at 30 Hz | Today's `/state` at 20 Hz |
|---|---|---|---|---|
| MuJoCo NAO (41 bodies) | ≤ 41 | ≤ 25 KB/s (0.2 Mbit/s) | — | ≈ 140 KB/s |
| MuJoCo galbot (104 bodies) | ≤ 104 | ≤ 62 KB/s (0.5 Mbit/s) | — | ≈ 350 KB/s |
| Fleet world, everything moving | 600–1000 (estimate) | 0.36–0.6 MB/s (2.9–4.8 Mbit/s) | 1.4–3 MB/s | — |
| Fleet world, one-robot interest set | 60–150 | 36–90 KB/s | — | — |
| First join to the fleet world | — | several MB of meshes and textures, then cached by hash | — | — |

- These are upper bounds. The NAO spends long periods paused during Gail holds, and most props are at rest.
- Gateway egress for 50 full-fleet viewers is at most about 240 Mbit/s on the LAN. Public egress would need caps (Q11).
- Encoding 1000 transforms takes microseconds. The cost is fan-out in the gateway, not work in the physics process.

---

## 5. Driving (question 2)

### 5.1 Principle

A viewer drives the world, never the brain. Anything that affects a brain-bound robot must arrive through physics the engine simulates: a toy rolls into it, the NPC teacher walks past, food appears. It reaches the brain only through the robot's own sensors and the existing AER path.

The gateway holds no AER or control-API credential (V2), so even a bug in it cannot write neuron inputs.

### 5.2 Intent classes

| Class | Examples | Level | Applied by | Limits |
|---|---|---|---|---|
| Camera, selection, overlays | orbit, follow an entity, show the collision layer | observe | the client only ("follow" also narrows the interest set) | — |
| Subscription | world, entity filter, level of detail, rate | observe | gateway | at most 4 streams per user; rate ≤ 60 Hz |
| World objects | push or roll a ball, move a block, drop food, press the button | use | the world logic: MuJoCo command queue; Webots ecology supervisor | 2/s, burst 5; 10/s per world; bounded force or impulse; teleport only for props at least 0.5 m from every robot, not in contact, and inside declared bounds |
| NPCs and actors | rover waypoints, NPC teacher path, caretaker presents food or power | use | the NPC's own controller (the rover's bounded 3 N supervisor drive; the MuJoCo `npc_actor` mocap path with speed limits) | one lease per actor; latest-wins targets ≤ 20 Hz; 500 ms dead-man |
| Teleoperating a body with no brain | drive a spare archetype or a brainless hexapod | control | new `Control::Teleop` arbitration mode: targets replace the NPC policy's motor intents and go through the same actuation (limits, causal filters, servo law) | only while no brain is bound; lease; dead-man to neutral; refused once a binding arrives |
| Session | pause, step, reset, arm, checkpoint, restore | control | the physics owner | only on private worlds the requester owns; never on shared worlds |
| Emergency stop | disarm | control on one's own world, or operator | the physics owner's stop path | audited |

### 5.3 How intents enter MuJoCo

- The service already sends typed commands to the physics-owner thread through a bounded queue. It applies them at a step boundary, checks the model digest and reset epoch, and replies "applied", "conflict" or "ambiguous" (`service.rs:117–140`, `:229–330`).
- Intents join that loop as typed variants on the new listener. The legacy `/command` route stays as it is, for Minecraft.
- Hooks available today:
  - voxels: `place_voxel`, `replace_voxels`;
  - mocap actors: `set_mocap_pose`, `npc_actor.rs`;
  - `needs-v1` sources and the caretaker (`world.rs`).
- Movable toys first need the play area in the MuJoCo world (audit gap G9).
- `Control::Teleop` extends the arbitration in `aarnn_embodiment::npc::Control` (`npc.rs:11–36`) with the same rule as `Npc` and `Silent`: unbound bodies only.
- The physics owner checks the world policy again for every intent (defence in depth), so a gateway bug cannot move a brain-bound body.

### 5.4 How intents enter Webots

- The ecology supervisor already drives every `NM_PLAY_*` object and the rover, and it is the only writer of their fields.
- Add an interaction inbox that the supervisor polls every step without blocking. It would follow `dphys_view.hpp`: an atomically replaced JSON file checked by mtime, or a local datagram socket.
- Under dphys, every worker runs the supervisor and acts only on the bodies it owns (`dphys_view.hpp:11`). Requests can therefore go to every worker, and each one applies only its own targets. The coordinator can relay requests to workers on other hosts.
- Until that relay exists, Webots driving works on the single-instance world only.
- The adapter writes the inbox only on the world host. The merger stays read-only.

### 5.5 What is forbidden

The gateway enforces this list, and the physics owner enforces it again.

1. Writing to neuron inputs, sensory frames, AER, motor outputs or the brain's control API.
2. Any intent on a brain-bound body: joint targets, poses, teleports, forces, impulses or righting.
   - This covers the shared NAO (`AARNN_NETWORK_SHARED_SNN`) and `nao_0` at all times, whether or not the Gail mirror hold is active.
3. On shared worlds: pause, step, reset, load, mode changes and real-time changes. The merger already drops these.
4. Changing physics parameters (timestep, solver, friction, gravity, contact parameters), editing models, or adding objects that are not in the world's interaction catalogue.
5. Viewer-only markers in the simulated scene (V3).
6. An intent whose epoch is stale. It is rejected. An ambiguous outcome is never retried automatically, as in Minecraft.

### 5.6 Policy for the shared fleet world

- **Default:** observe-only.
- **If the owner enables `use` there:**
  - only the play-area props and the rover;
  - refused within 1.5 m of the shared NAO while its Gail mirror hold is active. The controller would publish the hold state in the robot's `customData` for the supervisor to read; today it only shows as the amber eye LED;
  - at most 10 interactions per second in the whole world.
- **Gail stays first.** The viewer and driving path never touches the brain or Gail. Its only effect on the NAO is ordinary sensory content from the world.
- **Possible operator "rescue":** a control-level intent that asks the supervisor's existing righting routine to free a stuck NAO. That routine already has a 15 s back-off. This needs an owner decision (Q4).

### 5.7 Auth, leases, rate limits and audit

**Levels.** These map onto Customers `service_access`: viewing a world needs `<world's service>:observe`; driving needs `use` or `control`. Each world declares its service key:
- shared Webots worlds use `webots`;
- MuJoCo and hosted-brain worlds use `aarnn`.

The alternative is a new key (Q1).

**Tenant scope.** `service_access` is granted per service, not per world. The gateway therefore keeps a per-world ACL (the owning team or user of each hosted-brain world). Customers see only their own worlds in the directory.

**Session checks.**
- The gateway validates the session with Customers, as `webots_service` does through the central auth API, at connect and at least every 60 s. There is no per-frame auth.
- Service-account tokens, used by agents, need explicit `service_access` entries. This is the estate rule: no human fallback grants.

**Leases.** One driver per actor or body at a time (30 s, renewable). Other viewers can see who holds a lease.

**Rate limits.** Token buckets per user and per world, with the numbers in §5.2. The gateway enforces them, and the physics owner's bounded queue checks again.

**Audit.** Every intent and its outcome go to an append-only log: user, world, target, parameters, decision, and the physics step at which it was applied. An nmchain copy is optional and later.

### 5.8 Agents

Programmatic drivers (tests, Conductor, a Gail agent, an MCP tool) use the same protocol, with service-account tokens. An MCP surface fits the estate MCP directive later: list worlds, read poses, render a still with the reference renderer, propose intents.

---

## 6. Clients (question 3)

### 6.1 Rust core and C ABI

**New crates and binaries:**

| Item | Contents |
|---|---|
| `crates/aarnn-viewer-proto` | prost messages (prost 0.14 is already in the tree), transform packing, quantisation, recording format (MCAP) |
| `crates/aarnn-viewer-core` | session runtime (its own small tokio runtime on background threads); WebSocket client; token and ticket handling; scene cache; on-disk asset cache keyed by content hash; tessellation; coordinate conventions; jitter buffer and interpolation; intents with client-side validation and rate limiting; metrics |
| `crates/aarnn-viewer-ffi` | cdylib plus rlib; C header and C# bindings generated by a script, as `scripts/generate_embodiment_ffi.py` does today |
| `crates/aarnn-viewer-server` | `Source` trait, MuJoCo source glue, W3D adapter, gateway library |
| `aarnn-viewer-gateway` | the gateway binary |
| `tools/aarnn-viewer` | the reference viewer |

**ABI conventions**, as in `aarnn-embodiment-ffi`:
- integer handles;
- caller-owned buffers with explicit counts;
- negative return codes and a thread-local last error;
- panics caught at the boundary;
- an ABI version constant.

**Threading.** No callbacks into managed code. The engine polls from its main thread, and every call is non-blocking. Appendix B sketches the API.

### 6.2 Unity

**Recommendation:** C# over the Rust native plugin, through P/Invoke.

| | P/Invoke over the Rust core | Pure C# |
|---|---|---|
| One implementation shared by Unity, Unreal and the reference viewer | yes | no: a third copy of the protocol, interpolation and auth |
| Owner rule "prefer Rust throughout" | yes | no |
| Platforms | desktop Linux, Windows and macOS now; Android, iOS and VR later by cross-compiling the core | everywhere, including Unity WebGL |
| Testing without an Editor | core under `cargo test`; wrapper under `dotnet test` | `dotnet test` |

- WebGL builds are covered by the browser client instead: later, the same core compiled to wasm.
- Because `nmview` is documented protobuf, a pure C# client remains possible if one is ever needed.

**Layout:**
- `NeuralMimicry.Viewer`: a netstandard2.1 library with no UnityEngine references. It holds the P/Invoke bindings, a `SafeHandle` and the scene-record parsing, so it can be tested with `dotnet test`.
- Unity package `com.neuralmimicry.viewer`:
  - `NmViewerSession`;
  - `NmViewerSceneBuilder`: GameObjects, meshes and materials from scene records;
  - transform application through a `TransformAccessArray` job;
  - a camera rig;
  - a UI Toolkit panel for status and driving.
- URP rendering; native libraries under `Plugins/<platform>`.
- Target a current LTS (Unity 6). The old package targeted 2022.3.

### 6.3 Unreal

A new plugin, `sim/unreal/Plugins/NmViewer`:
- A runtime module loads the cdylib with `GetDllHandle`, as `NmEmbodimentWorld.cpp:117` does today.
- `UNmViewerSubsystem` owns the session. `ANmViewerWorld` creates components per node.
- Meshes are built with `ProceduralMeshComponent` (already a dependency) or as runtime `UStaticMesh`. Repeated scenery primitives use instanced static meshes.
- Transforms are applied in `Tick` with teleport. Physics is disabled, and collision is query-only, for picking.
- Enhanced Input; a UMG panel; `NmViewerGameMode` replaces `NmSimGameMode`.
- No dependency on the Sockets or HTTP modules: Rust does the networking.
- An engine-independent, header-only C++ RAII wrapper (`nm_viewer.hpp`) can be tested with plain g++.
- Target UE 5.8, which is installed.

### 6.4 Other clients

- **`aarnn-viewer`** (Rust), with subcommands:
  - `dump`, `stats`, `check`, `record`, `replay`;
  - `render --png`, using a CPU rasteriser;
  - `view`: an eframe window on glow, the same stack as the existing UI.
- **Browser.** `webots-view` and `physics-view` stay meanwhile. Later, the core compiled to wasm with a WebGL renderer replaces the `physics-view` polling.
- **Minecraft** keeps its CI-tested `/state` polling. The service can later serve `/state` from the same latest frame (fixes F2). A Java `nmview` client is optional: on the 26.2 profile, Java 25's FFM API could call the C ABI. Bedrock cannot.

### 6.5 What stays in the engine and what moves to Rust

| Concern | Engine (C# / C++) | Rust core |
|---|---|---|
| Rendering: materials, lights, shadows, post-processing | yes | — |
| GameObjects or Actors, meshes and materials built from scene records | yes | supplies tessellated buffers and material parameters |
| Camera, input mapping, UI widgets | yes | — |
| Transport, TLS, reconnect, tickets and tokens | — | yes |
| Protocol decoding and versioning | — | yes |
| Scene cache, asset cache, hashing | — | yes |
| Coordinate conversion | — | yes |
| Interpolation, jitter buffer, clock | — | yes |
| Intents: encoding, validation, client-side rate limits | the UI only | yes |
| Recording and replay | — | yes |
| Metrics and logging, never secrets | — | yes |

---

## 7. Retiring the physics paths (question 4)

### 7.1 Inventory

| Path | What it is | Fate |
|---|---|---|
| Unity `Runtime/Robots/*.cs` (five robots, `NmCelegansContactRelay`, `NmNaoOem.generated.cs`) | hand-written physics actors | dead |
| Unity `Runtime/Embodiment/EmbodimentFactory.cs`, `EmbodimentNative.generated.cs`, `Editor/EmbodimentEditor.cs` | native physics factory and ABI bindings | dead |
| Unity `NmAerClient.cs`, `NmBrainConnector.cs`, `NmOutputDecode.cs`, `NmRobotBase.cs`, `NmSimulationManager.cs` | brain I/O and decoding in the engine | dead: brains connect only to physics owners |
| Unity `NmHabitat.cs`, `NmRobotAppearance.cs`, `Resources/NmSimContent.json` | catalogue rendering | replaced by the stream's scene |
| Unity `NmNaoChat.cs`; Unreal `NmNaoChatComponent.*` | chat client of the NAO social proxy (not physics) | keep as a separate opt-in panel that talks to the proxy, outside the viewer stream; review later |
| Unreal `Robots/*Actor.*` (five robots), `NmNaoOem.generated.h` | hand-written physics actors | dead |
| Unreal `NmEmbodimentWorld.*` | native Chaos factory | dead |
| Unreal `NmAerClient.*`, `NmOutputDecode.h`, `NmRobotBase.*`, `NmSimManager.*` | brain I/O and decoding in the engine | dead |
| Unreal `NmSimGameMode.*` | spawns robots | replaced by `NmViewerGameMode` |
| Unreal `NmSharedContent.*`, `NmSimContent.generated.inl` | catalogue content | replaced by the stream's scene |
| Scripts `run_unity_sim.sh`, `run_unreal_sim.sh`, `run_native_embodiment.py` | launchers for physics in the engines | deprecate, then delete |
| The Unity and Unreal parts of `scripts/qa/run_embodiments.py`, `probe_nao_native.py`, `probe_embodiment_*.py`, `test_unreal_output_decode.cpp`, `test_legacy_output_decode.py`, `test_simulator_content.py`, `sim_content.py` | QA and content generation for the engines | remove those parts; keep Minecraft and WebGL |
| `scripts/generate_nao_engine_tables.py`; the C# output of `generate_embodiment_ffi.py` | generators for the engine bodies | delete once nothing uses them |
| xtask suites `lec-crow-unreal-passive`, `-unreal-neural`, `-unreal-lifecycle`, `-unreal-render`; the Unity rows (already blocked) | Chaos energy lanes and engine acceptance | retire; keep the historical evidence |
| `sim/content/embodiments/graphs/`, `scripts/embodiment_graph.py`, `nm_embodiment_verify_graph` | rigid graphs; their only consumers are the two factories | stop regenerating; delete with the factories (Q10) |
| `aarnn-embodiment-ffi`, the generated USDs, MJCF and Webots outputs, Minecraft | used by Isaac, MuJoCo, Webots and Minecraft | keep |

### 7.2 The stale digests

- Do not regenerate rigid graphs for Unity or Unreal: viewers never read them.
- Until deletion, document the native factory routes as deprecated and expected to refuse every body (F1). Then nobody mistakes a refusal for a new regression.

### 7.3 Deprecation plan

| Step | When | Action |
|---|---|---|
| D0 | with P0; documentation only | The `sim/unity`, `sim/unreal` and embodiments READMEs say that engine physics is frozen and deprecated. No new physics work goes there. |
| D1 | once the reference viewer and Unreal show the fleet world and a MuJoCo world | Launchers print a deprecation notice and exit non-zero unless given `--legacy-engine-physics`. The `unity` and `unreal` columns of the acceptance matrix switch to viewer rows; the physics rows become `retired`, not `fail` or `blocked`. |
| D2 | one release after D1, if no one objects | Tag `legacy-engine-physics-v1`. Delete from main: actors, factories, in-engine AER clients, rigid graphs and their generator, NAO engine tables, and the xtask suites. Chat stays, behind the social proxy. |
| D3 | after D2 | Remove the C# emitter of `generate_embodiment_ffi.py` if nothing else uses it. |

Nothing is deleted while a consumer still uses it. Before D2, check:
- the Unreal lane of `run_nao_social.py` (scenario SIM-NAO-INTERACTION-001, an "opt-in legacy reference");
- the content generator shared with Minecraft and WebGL.

---

## 8. Testing without editors (question 5)

### 8.1 Headless: no editor, no GPU

1. **Unit and property tests** (`cargo test`):
   - codec round trips;
   - quantisation bounds: at most 0.05 mm at 100 m, and at most 0.01°;
   - coordinate conversions. Property: `convert(compose(a, b)) == compose(convert(a), convert(b))`, for both Unity and Unreal;
   - interpolation and discontinuities;
   - the jitter buffer under synthetic jitter;
   - intent validation.
2. **Golden streams.**
   - Inputs: W3D captures from the dphys test engine (`scripts/dphys/test_engine`) and from the parallel-run merger, never from production; and deterministic lock-step captures from the MuJoCo service.
   - Run them through the adapter to `nmview`. Compare hashes and semantic checks:
     - entity counts;
     - no ghosts;
     - no unknown IDs;
     - stable keys through a handoff;
     - late-join equivalence.
   - Fixtures stay at 5 MB or less each, zstd-compressed, in MCAP.
3. **Non-interference.**
   - MuJoCo service step cadence (p50 and p99) with 0, 1 and 16 viewers, one of them stalled. Budget: under 1 % change.
   - A stalled downstream of the W3D adapter must not slow the merger's relay.
4. **Reference viewer.**
   - `aarnn-viewer check` against a live headless MuJoCo service in CI.
   - `render --png` against CPU-rendered goldens, with a tolerance.
5. **C ABI.**
   - A C test program and the C++ RAII wrapper, built with gcc and g++ against the generated header and the cdylib.
   - `dotnet test` on `NeuralMimicry.Viewer` against the same cdylib: marshalling, `SafeHandle` lifetime, buffers.
6. **Soak.** 24 hours against the parallel-run merger (port 47492, when it is running) and a MuJoCo service. Memory must stay flat, with no drops beyond policy.
7. **Security.**
   - Forbidden intents are rejected at both the gateway and the physics owner.
   - Tickets are single-use.
   - A log-scraping test finds no tokens in logs.
   - The W3D client sends exactly one message, its subscription.

### 8.2 What needs an Editor or a licence

- **Unity:**
  - What needs it: importing the package, play-mode tests, standalone builds, rendered screenshots.
  - These need an Editor and an activated licence; batch mode needs activation too.
  - No Editor exists here. This blocks only P7's exit.
- **Unreal:**
  - What needs it: compiling the plugin (UBT or UAT) and running automation tests (`-nullrhi` for logic; a real RHI for render checks).
  - UE 5.8 is installed on the laptop, and rendered acceptance needs its GPU.
  - Use inside the company is free. Distributing a viewer to customers needs a check of Epic's current terms (Q7).

### 8.3 CI (self-hosted runners only)

- **New workflow:** a path-filtered `viewer.yml`, like `minecraft.yml`, on `[self-hosted, Linux, X64]` and the ARM64 runner. It runs:
  - the viewer crates' tests;
  - the golden tests;
  - the C and C++ harness;
  - `dotnet test` (setup-dotnet on the self-hosted runner);
  - the CPU render goldens;
  - a headless MuJoCo service checked by `aarnn-viewer check`.

  The 85-minute X64 Verify is unchanged.
- **Not in CI:**
  - Unity: no Editor or licence.
  - Unreal builds: no runner has UE, and an install is large. If the owner wants a lane, it would be a manual `workflow_dispatch` on a runner labelled `unreal` (the laptop or a gpu-x host). Otherwise run it locally and attach the evidence.
- **simulation_environment changes** (the supervisor inbox, the merger asset fix) run in that repository's CI, under the existing hosted-runner exception.
- **Implementation constraint:** at most two heavy cargo jobs at once on any host, including agents.

### 8.4 GPU hosts

- **Cluster GPUs:**
  - gpu-a and gpu-b: RTX 3060, used for Gail inference; gpu-a also runs the production Webots world;
  - llm-host: RTX 2000 Ada, running Gail's 27B model.

  None is needed. The gateway uses only CPU, and clients render on their users' machines.
- **Rendered acceptance** for Unreal and Unity happens on the laptop's NVIDIA GPU:
  - one capture at a time;
  - check `dmesg` for "RC watchdog" before and after (the 23 Nov lock-up);
  - the reference viewer's captures use CPU rendering (glow on llvmpipe).
- **Current laptop state:** on 15 Dec, `nvidia-smi` reported a driver/library version mismatch. Laptop GPU rendering needs a reboot first.

---

## 9. Deployment (question 6)

### 9.1 Where each part runs

| Component | Where | Notes |
|---|---|---|
| MuJoCo source | inside each `aarnn-physics-service` | A second listener, `--view-listen`, carries `nmview` and typed intents only. Loopback by default. In k3s it binds the pod IP, with a service-account token and a NetworkPolicy that admits only the gateway. The legacy routes stay on loopback. |
| W3D adapter | inside the gateway (k3s on a cpu-x host), reading the merger over the LAN | Keeps XML parsing off gpu-a, which is below real time and which the dphys host policy limits to a 0.5 share. Add the gateway nodes' IPs to the dphys nftables allow list. Before the dphys cut-over: read gpu-a:1234 with `w3d;broadcast` only with owner approval, and only behind the readiness gate (F4, Q12). |
| Gateway | k3s Deployment in namespace `aarnn-viewer`, on cpu-x nodes; never gpu-b; not gpu-a, which runs the world | ClusterIP; Ingress manifest present but disabled; 1–2 CPU and at most 1 GiB per replica; Prometheus metrics |
| Webots interaction inbox | ecology supervisor on the world host and on every dphys worker | Phase P8 |
| Hosted-brain worlds | one k3s pod per customer body, running `aarnn-physics-service` with the brain bound | Headless and CPU-only. Registered in the gateway directory with a tenant ACL. |
| Development | laptop, loopback | `aarnn-physics-service --profile crow_corvus_corone --view-listen 127.0.0.1:8093`, then `aarnn-viewer view ws://127.0.0.1:8093` |

### 9.2 Fit with swarmhpc and k3s

- A new `aarnn_viewer` role or manifest set, with an image pinned to an aarnn_rust release on GHCR. It uses the same pull-secret procedure as the other tenants.
- Extend the `webots_distributed_physics` nftables allow list.
- Reach Customers at its internal URL; keep secrets as Kubernetes Secrets.
- No change to edge-proxy, nginx or DNS.

### 9.3 The hosted-brain product

- A customer's world is one MuJoCo service with their brain bound, plus the gateway. This avoids running a Webots instance per customer, which matches audit recommendation 1.
- Customers watch through the gateway, in a browser (later, the wasm client) or a Unity or Unreal app.
- They drive according to their world's policy, with `use` or `control` on their own world.
- Session controls are allowed on a customer's own world. Pausing it also pauses their own brain's sensory stream, and the UI says so.

### 9.4 Exposure gates

Each gate needs owner review before it opens:

1. internal LAN only;
2. staff, through VPN or `kubectl port-forward`;
3. a public route (for example a view hostname, through edge-proxy to deploy-host), with TLS, egress caps and abuse limits;
4. customer worlds, with billing.

---

## 10. Implementation plan

Effort is in agent-days, including tests.

| Phase | Content | Effort | Depends on | Exit criteria |
|---|---|---|---|---|
| P0 | Owner decisions (Q1, Q2, Q6 are blocking). Captures: W3D from the test engine and the parallel-run merger, including a handoff, an LED change, a play-area colour change and a righting; MuJoCo lock-step runs (crow NPC, NAO silent, galbot meshes). Measure Webots update cadence, fields, node counts and bytes per second. ADR and `proto/nmview/v1`. D0 notices. | 2–3 | owner | Numbers recorded; proto reviewed |
| P1 | `aarnn-viewer-proto`, `aarnn-viewer-core`, and the `aarnn-viewer` CLI (dump, check, stats, record, replay) | 5–7 | P0 | All tests pass offline |
| P2 | MuJoCo source: scene from `mjModel`; latest-wins publication; `--view-listen`; `/v1/assets`; `/state` served lazily from the latest frame (fixes F2) | 4–6 | P1 | `check` passes on a live service; step cadence changes by under 1 % with 16 viewers |
| P3 | Reference graphical viewer: egui window and CPU render goldens | 3–5 | P1 (P2 for live data) | Golden streams from both engines render |
| P4 | W3D adapter: send whitelist; readiness gate; X3D to scene; assets fetched once; field mapping; stable keys; discontinuity detection | 6–9 | P1, P0 captures | Handoff golden passes; 24-hour soak on the parallel-run merger with no merger-side effect |
| P5 | Gateway: directory, auth, ACL, fan-out, interest sets, metrics, audit. k3s manifests (ClusterIP only), nftables allow list, `viewer.yml` CI | 5–7 | P2, P4 | Internal viewers watch the fleet world and a MuJoCo world; no public route |
| P6 | `aarnn-viewer-ffi`, C and C++ harness, Unreal `NmViewer` plugin | 6–9 | P1 (P5 for live data) | Unreal shows both worlds; `-nullrhi` automation test passes; rendered evidence from the laptop |
| P7 | Unity: generated C# bindings, `NeuralMimicry.Viewer` with `dotnet test`, the package | 6–9 (+3–5 with an Editor) | P6's ABI | `dotnet test` passes; play-mode tests once an Editor exists |
| P8 | Driving: intents, leases, limits, policies, audit. MuJoCo: voxels, NPC actor targets, `needs-v1` placement, `Control::Teleop`. Webots: supervisor inbox for props and rover, mirror-hold gating, later dphys relay. Drive UI in the clients | 8–12 | P5; G9 for MuJoCo toys; Q2–Q5 | The forbidden-intent suite passes; the shared world stays observe-only unless the owner enables it |
| P9 | Retirement steps D1–D3 | 3–5 | P3 and P6 parity | Legacy code removed; acceptance matrix updated |
| P10 | Optional: contact markers, speaker meters, live fields, retina channel; wasm browser client (+3–4) | 4–8 | P5 | Per item |

**Totals:**

| Scope | Agent-days |
|---|---|
| P0–P6 (every Webots and MuJoCo robot visible in the reference viewer and Unreal, internal only) | 31–46 |
| Plus P7 (Unity) | 37–55 |
| Plus P8 (driving) | 45–67 |
| Plus P9 (retirement) | 48–72 |
| Plus P10 (optional events) | 52–80 |

**Order.**
- MuJoCo comes before Webots: the service exists, and hosted brains will run on it.
- With two tracks in parallel (P2 → P6, and P4 → P5), internal viewing takes about 4–6 calendar weeks.

---

## 11. Risks

| # | Risk | Mitigation |
|---|---|---|
| R1 | W3D drifts across Webots releases and fork pins | Golden captures for each fork pin; a tolerant adapter that draws unknown nodes as boxes and logs them; P0 confirms the fields. Long term: a stable exporter in the fork. |
| R2 | Connecting during world load crashes Webots (F4) | Readiness gate; read through a coordinator-gated merger; never connect during production restarts; develop against the test engine. |
| R3 | A viewer pauses the shared world | Only `w3d;broadcast`, or through the merger; a send whitelist; a test that the adapter sends exactly one subscription message. |
| R4 | Viewer load slows physics (F2) | Latest-wins publication; non-interference tests; the gateway runs off the physics hosts. |
| R5 | Driving leaks into brain I/O or costs Gail | By construction: no brain credentials anywhere on the path. Policy checked twice. Tests that brain-bound bodies cannot be changed. Shared world observe-only by default; mirror-hold gating. |
| R6 | Robots pop at dphys handoffs | Stable keys; a golden capture of a handoff. |
| R7 | The merger's asset proxy stalls viewers (F3) | Fetch each asset once and cache it; fix the merger in simulation_environment. |
| R8 | Unity cannot be verified without an Editor; licence | Keep the MonoBehaviour layer thin; `dotnet test`; owner decision Q6. |
| R9 | Unreal licence terms for distribution; a toolchain over 50 GB | Internal use first; check the terms before shipping to customers. |
| R10 | Public exposure and tenant isolation | Exposure gates; per-world ACL; single-use tickets; no tokens in URLs or logs. |
| R11 | Bandwidth and egress | Interest sets, levels of detail, caps. |
| R12 | Viewers render differently from the robot's own cameras | Label it: the viewer is not the brain's view. The optional retina channel shows what the brain actually receives. |
| R13 | Two protocols remain (Minecraft's `/state` and `nmview`) | Accept for now; unify later. |
| R14 | Scope creep into art and asset pipelines | Render what the physics model contains; no hand-made art in v1. |
| R15 | GPU contention or lock-ups during render tests | CPU goldens in CI; one capture at a time on the laptop. |

---

## 12. Open questions for the owner

| # | Question | Recommendation |
|---|---|---|
| Q1 | Auth keys: reuse `webots` and `aarnn` with a per-world ACL in the gateway, or add a new `viewer` service key? | Reuse, with the ACL |
| Q2 | Shared fleet world: stay observe-only, or enable `use` for the play-area props and the rover? | Observe-only for now |
| Q3 | Mirror hold: is "no interactions near the shared NAO during the hold" enough, or should all shared-world driving stop during a hold? | — |
| Q4 | May operators rescue a stuck NAO through the supervisor's righting routine, at `control` level, when no hold is active? | — |
| Q5 | Teleoperation scope: only bodies with no brain, and NPC actors? Any teacher or kinesthetic mode on a brain-bound body? | Only unbound bodies and actors; a teacher is a separate body |
| Q6 | Is Unity still wanted? If yes: which host for the Editor, and which licence tier? | If not, Unreal and the browser first |
| Q7 | Is a customer-distributed Unreal viewer intended (licence check), or internal and demo use only? | — |
| Q8 | May viewers see what the brain receives (retina, ommatidia, sensor vectors)? This touches hosted-brain IP and privacy. | — |
| Q9 | NAO voice and hearing audio for viewers: later, or never? | — |
| Q10 | Rigid graphs and their generator: delete with the factories, or regenerate and keep? | Delete |
| Q11 | Public exposure: when, under which hostname, with what egress caps and how many viewers per world? | — |
| Q12 | Before the dphys cut-over, may the adapter read gpu-a:1234 with `w3d;broadcast` behind a readiness gate, or must it wait for the production merger? Separately: should the public Webots stream go through a merger, so viewers can never pause the world again? | — |
| Q13 | Default display scale for the bio fly: physics scale (×8) or true size? | — |
| Q14 | May streams of customer worlds be recorded and kept? | — |
| Q15 | Minecraft: stay on `/state`, or move to `nmview`? | Stay for now |

---

## Appendix A. Protocol sketch (`proto/nmview/v1/nmview.proto`)

```proto
syntax = "proto3";
package nmview.v1;

message Envelope {
  oneof body {
    Hello hello = 1;  Scene scene = 2;  SceneDelta scene_delta = 3;
    Keyframe keyframe = 4;  Frame frame = 5;  IntentResult intent_result = 6;  Bye bye = 7;
    Subscribe subscribe = 16;  Intent intent = 17;  Ping ping = 18;
  }
}
message Hello { uint32 protocol = 1; string world_id = 2; string engine = 3; string authority = 4;
                repeated string capabilities = 5; string granted_level = 6; }
message Pose { repeated double position = 1; repeated double quaternion_wxyz = 2; }  // rest poses only
message Visual { oneof geometry { Primitive primitive = 1; bytes mesh_sha256 = 2; }
                 uint32 material = 3; Pose local = 4; Layer layer = 5; }
message Node { uint32 id = 1; string stable_key = 2; uint32 parent = 3; uint32 entity = 4;
               Pose rest = 5; bool dynamic = 6; FrameOf frame_of = 7; repeated Visual visuals = 8; }
message Entity { uint32 id = 1; string name = 2; Kind kind = 3; string profile = 4; bool brain_bound = 5;
                 bool drivable = 6; string controller_mode = 7; string io_digest = 8; double display_scale_hint = 9; }
message Scene { uint64 scene_epoch = 1; World world = 2; repeated Node nodes = 3; repeated Entity entities = 4;
                repeated Material materials = 5; repeated MeshRef meshes = 6; repeated Light lights = 7;
                repeated Field fields = 8; }
message Frame { uint64 seq = 1; uint64 scene_epoch = 2; int64 sim_time_us = 3; int64 source_wall_us = 4;
                float rtf = 5; bytes transforms = 6;  // packed: varint node delta, 3×f32, smallest-three 3×i16
                repeated MaterialState materials = 7; repeated Event events = 8; }
message Subscribe { string world_id = 1; repeated string entities = 2; Lod lod = 3; uint32 max_rate_hz = 4;
                    uint64 resume_epoch = 5; uint64 resume_seq = 6; }
message Intent { uint64 intent_id = 1; string kind = 2; string target = 3; bytes params_json = 4;
                 uint64 scene_epoch = 5; }
message IntentResult { uint64 intent_id = 1; Status status = 2; string reason = 3; uint64 applied_step = 4; }
```

## Appendix B. C ABI sketch (`aarnn-viewer-ffi`)

```c
#define NMV_ABI_VERSION 1u
uint32_t nmv_abi_version(void);
int32_t  nmv_last_error(uint8_t *out, uint32_t capacity);
int32_t  nmv_open(const uint8_t *config_json, uint32_t len, uint64_t *out_session);  /* endpoint, world, cache dir, convention */
int32_t  nmv_set_credential(uint64_t s, const uint8_t *secret, uint32_t len);        /* never logged */
int32_t  nmv_close(uint64_t s);
int32_t  nmv_status(uint64_t s, uint8_t *out_json, uint32_t capacity);
int32_t  nmv_next_scene_record(uint64_t s, uint8_t *out_json, uint32_t capacity);    /* 0 when none pending */
int32_t  nmv_mesh_counts(uint64_t s, uint64_t mesh, uint32_t *vertices, uint32_t *indices);
int32_t  nmv_mesh_copy(uint64_t s, uint64_t mesh, float *positions, float *normals, float *uvs,
                       uint32_t vertex_capacity, uint32_t *indices, uint32_t index_capacity);
int32_t  nmv_sample(uint64_t s, double display_time_s, uint32_t convention,
                    float *pose7_per_node, uint32_t node_capacity);                  /* world poses, engine convention */
int32_t  nmv_next_event(uint64_t s, uint8_t *out_json, uint32_t capacity);
int32_t  nmv_send_intent(uint64_t s, const uint8_t *intent_json, uint32_t len, uint64_t *out_intent_id);
/* Caller-owned, aligned, non-overlapping buffers sized by explicit counts. Negative results are errors;
   nmv_last_error explains them. All calls return without waiting for the network. */
```
