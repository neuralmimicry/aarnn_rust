# ADR-0007: Keep server-managed simulation input available without a viewer

Status: Accepted for virtual simulation gateways only. Production enablement
still requires the per-network grant, service identity and rollout checks in
this decision; it does not enable workstation or physical-device I/O.

## Context

The Webots world and its robot controllers run as a persistent server service.
The browser is an authenticated observer and may disconnect while the world
continues. Its controllers submit virtual sensor readings under the `webots`
service identity. These readings are not captured from a user's local camera,
microphone, keyboard, display, USB device or other physical peripheral.

The ordinary `/api/aer/inject` route is a workstation peripheral route. Its
exact brain grant and short-lived locally consented PeripheralSession are
required together. Treating a robot controller's idempotency `session_id` as
that consent session would weaken INV-017. Requiring the browser observer to
renew a workstation session would also couple the independent server world to
the viewer's connection.

## Decision

1. Preserve `/api/aer/inject` and all workstation peripheral routes with their
   existing exact-scope, active-session, local-consent and revoke checks.
2. Add a separate `/api/simulation/aer/inject` route for virtual simulation
   gateways. It accepts only authenticated service accounts on the explicit
   simulation-ingress principal allow-list and requires the existing exact
   brain-scoped `PeripheralInput` grant plus `aarnn:use`. The allow-list names
   service identities; it does not duplicate the per-brain permission map.
3. The simulation route uses the same bounded, placement-aware prepare/commit
   admission as the workstation route. It requires a stable producer
   `session_id` and source step for idempotency. A producer ID is not an
   authorization credential.
4. The route accepts virtual-world observations only. It cannot capture local
   devices, create a PeripheralSession, attach USB/AER hardware or authorize
   physical/global actuation. Webots actuators remain inside the sandboxed
   simulator.
5. The service permission is independent of browser sessions. Disconnecting
   a viewer does not stop the Webots systemd service. Removing the exact
   per-brain grant, removing the service identity from the allow-list or
   stopping the world service denies further simulated inputs. The viewer
   continues to require its normal authenticated browser session.
6. Keep the route disabled unless authentication is active and both the
   service-principal allow-list and exact brain-scoped grant are configured.
   Log the service principal, network, producer session and source step, never
   the bearer or raw neural payload.
7. In a multi-robot deployment, use one shared monotonic wall-clock reference
   for pacing deadlines and measuring per-network computation/communication
   latency. Record versioned host-clock mappings and uncertainty. A network
   that finishes a cycle earlier may proceed independently; the shared
   reference never advances or orders biological events and creates no
   slowest-network barrier. Each brain retains its own logical clock and
   source-time mapping, as specified in Section 3.4.
8. A mirrored LLM exchange has priority over embodied exploration of the same
   network. Gail mirrors each exchange through `/api/llm/mirror` and reads the
   network's output back as the brain's answer, so robot senses must not mix
   into it. While an exchange for a network is being stimulated, and for
   `--simulation-mirror-hold-ms` (default 3000; env
   `AARNN_SIMULATION_MIRROR_HOLD_MS`, 0 disables) after it ends, the
   simulation route answers `202` with `status: deferred`,
   `reason: llm_mirror_active` and `retry_after_ms`, and injects nothing.
   `/api/activity` reports the same state as `llm_mirror`. Controllers pause
   (finish any running motor primitive, then hold a safe posture) and resume
   exploring when frames are admitted again. `202` keeps older controllers,
   which treat any `2xx` as admitted, from backing off. With Gail's measured
   rate (about 500 exchanges an hour, median gap 7 s) a 3 s hold leaves the
   robot about 60 % of the time to explore.

   The mirror and the robot are served by different processes. Production
   runs two `web_ui` gateways from one image against one orchestrator: the
   public web UI (`aarnn-web-ui`, the ingress the Webots controllers call)
   and the cluster-internal control API (`aarnn-control-api`, ClusterIP
   only), where Gail mirrors. The mirror stays on the control API because its
   learned output decoder lives under that process's runtime root. The
   per-network mirror tracker is in-process, so the control API exports its
   own state on `GET /internal/llm-mirror/activity?network_id=…` when started
   with `--export-mirror-activity` (env `AARNN_EXPORT_MIRROR_ACTIVITY`), and
   the web UI reads it from each `--mirror-activity-peers` base URL (env
   `AARNN_MIRROR_ACTIVITY_PEERS`). The web UI merges the peers' state with
   its own: active if any is active, in-flight exchanges summed, the longest
   retry hint and hold, the shortest known idle time. The merged state drives
   both the `202` deferral and the `llm_mirror` field of `/api/activity`.
   Each peer read has a 300 ms budget, and one read per network serves every
   caller for 250 ms (single-flight), so a burst of robot frames makes one
   call and peer state reaches the robot at most about half a second late.
   The export answers with the exporter's local state only, never a merge,
   so gateways that list each other cannot loop.

   Peer reads fail open. A peer that cannot be read (down, restarting, slow,
   or not exporting) contributes nothing: frames are admitted, the merged
   state reports the count in `peer_errors`, and the web UI logs at most one
   warning a minute. The deferral exists to keep the brain's answer clean,
   not for safety, so an outage of the control API must not stop the robot.
   The cost is that a robot frame admitted during such an outage may mix
   into an exchange's answer.

   The export route carries no user authentication. Its answer is timing
   only (whether an exchange holds a network, and for how long), it is off
   by default and then not served at all (`404` on the public web UI), and
   production enables it only on the ClusterIP control API, which has no
   ingress. As a second guard, the route answers `404` to any request that
   carries proxy forwarding headers (`Forwarded`, `X-Forwarded-For`,
   `X-Real-IP`), which the ingress controller always adds. Reusing the
   orchestrator bearer instead was rejected: it authorises sensory input to
   the orchestrator, the control API does not hold it, and sending it over
   plain in-cluster HTTP for a timing-only answer would widen its exposure.
   A NetworkPolicy cannot select an HTTP path, and the control API's port
   must stay open to Gail and Conductor, so restricting that port to known
   callers is a separate hardening step.

## Consequences

The server-side ecology can continue after the browser disconnects without
falsifying workstation consent or introducing a fleet-wide neural barrier.
Network/API latency affects when a motor output reaches its simulator, while
the common Webots world clock continues independently. Controllers use the
shared monotonic reference to measure cycle deadlines and per-network latency;
a faster network need not wait for a slower one. Each AARNN brain keeps its
own logical time and versioned source-time mapping, and that wall-clock
reference never determines causal order.

Revocation is enforced on every input request through the authenticated
principal and existing brain-scoped grant. The gateway reuses an
authenticated bearer session from the shared auth service for
`--central-auth-cache-ttl-secs` (default 30; env
`AARNN_CENTRAL_AUTH_CACHE_TTL_SECS`, 0 checks every request), so revoking the
service token itself takes effect within that window. Removing the exact
grant or the allow-list entry is still immediate. Without the cache every
robot frame and every mirrored exchange queued behind a synchronous call to
the auth service, which made each frame take 3-19 s. Rollout must update the API route
and Webots client together; the old and new endpoint contracts are not
interchangeable. This ADR does not claim replicated Phase 7 management
authority, browser acceptance or neural-output acceptance.

Authority: user request for a persistent shared Webots world and common
simulation clock; `INV-002`, `INV-007`, `INV-015` and `INV-017`; Sections
16.5, 16.16–16.18, 17.4 and 21.13 of the distributed emulator specification.
