// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Embody launch: run a simulated body (MuJoCo, then Webots) with a chosen
//! network through the existing adapters, and read the run back frame by
//! frame for the co-view.
//!
//! Nothing here is a new bridge. A launch writes the same binding files
//! `scripts/mujoco_bindings.py` writes (per-brain contract, the bindings
//! map, the source record) and starts the existing processes:
//!
//! * the brain: `nn_tcp_server` serving a saved network under the strict
//!   reference contract, or `tcp_aer_ipc_bridge` in front of the desktop
//!   app's IPC socket (the network open in the app drives the body);
//! * the body: `aarnn-mujoco` (viewer window, or headless lock-step where
//!   physics waits for every brain reply) or
//!   `scripts/run_webots_embodiment.py` (native Webots controller);
//! * the arm file, created once the brain and body are ready, so physics
//!   starts with both attached.
//!
//! The body writes its trace (`--trace DIR`): per frame the step, time,
//! body positions, the sensor values sent and the motor rates received.
//! [`TraceTail`] reads it as it grows, so the GUIs show the robot and the
//! brain's input and output for the same frame (lock-step co-view).
//!
//! Only simulated engines launch. The real Freenove hexapod is armed only
//! on the robot itself (owner decision D2) and is refused here; Unreal,
//! Unity and Isaac have no explorer launcher yet. Portability stays
//! "untested" until a portability check passes.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::embody::{BindingCheck, Embodiment, Engine, NetworkIo};

/// How the body runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Interactive viewer window, wall-clock paced (MuJoCo), or Webots with
    /// rendering.
    #[default]
    Viewer,
    /// Headless; physics waits for each brain reply before the next 2 ms
    /// step, so the brain sees every frame.
    Lockstep,
}

/// Launch options.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Options {
    pub mode: Mode,
    /// Physics steps (2 ms each); 0 = until stopped (viewer only).
    pub steps: u64,
    /// Trace every n-th frame.
    pub trace_every: u32,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: Mode::Viewer,
            steps: 0,
            trace_every: 5,
        }
    }
}

/// Largest bounded run (steps of 2 ms: 2.8 h).
pub const MAX_STEPS: u64 = 5_000_000;

/// The brain a body attaches to.
#[derive(Clone, Debug, PartialEq)]
pub enum Brain {
    /// A saved network (snapshot JSON), served by `nn_tcp_server`.
    Snapshot(PathBuf),
    /// The desktop app's IPC socket, behind `tcp_aer_ipc_bridge`.
    Ipc(PathBuf),
}

/// Why an engine does not launch from the explorer (`None`: it does).
pub fn refusal(engine: Engine) -> Option<&'static str> {
    match engine {
        Engine::Mujoco | Engine::Webots => None,
        Engine::FreenoveHexapod => Some(
            "requires local arming on the robot: arming happens only on the robot itself (owner decision D2); the real-robot bridge is in progress",
        ),
        Engine::Unreal | Engine::Unity | Engine::Isaac => {
            Some("launch from the explorer is not available for this engine yet")
        }
    }
}

/// Executables a launch uses, and how to build the missing ones.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Tools {
    pub repo: PathBuf,
    pub mujoco: Option<PathBuf>,
    pub nn_tcp_server: Option<PathBuf>,
    pub bridge: Option<PathBuf>,
    pub python: String,
    pub webots_script: Option<PathBuf>,
    /// Build commands for what is missing.
    pub missing: Vec<String>,
}

fn find_bin(repo: &Path, env: &str, rel: &[&str]) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(env).map(PathBuf::from) {
        return p.is_file().then_some(p);
    }
    let mut roots = vec![repo.join("target")];
    if let Some(t) = std::env::var_os("CARGO_TARGET_DIR") {
        roots.push(PathBuf::from(t));
    }
    if let Some(r) = std::env::var_os("AARNN_REPO_ROOT") {
        roots.push(PathBuf::from(r).join("target"));
    }
    for root in roots {
        for profile in ["release", "debug"] {
            for r in rel {
                let p = root.join(profile).join(r);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// The repository the embodiment directory belongs to.
pub fn repo_of(embodiments_dir: &Path) -> PathBuf {
    embodiments_dir
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Locate the launch executables (`NM_MUJOCO_BIN`, `NM_NN_TCP_SERVER_BIN`,
/// `NM_TCP_AER_BRIDGE_BIN` override; otherwise the repository's, the
/// `CARGO_TARGET_DIR`'s or `AARNN_REPO_ROOT`'s build outputs).
pub fn tools(repo: &Path) -> Tools {
    let mut t = Tools {
        repo: repo.to_path_buf(),
        mujoco: find_bin(repo, "NM_MUJOCO_BIN", &["aarnn-mujoco"]),
        nn_tcp_server: find_bin(
            repo,
            "NM_NN_TCP_SERVER_BIN",
            &["examples/nn_tcp_server", "nn_tcp_server"],
        ),
        bridge: find_bin(repo, "NM_TCP_AER_BRIDGE_BIN", &["tcp_aer_ipc_bridge"]),
        python: std::env::var("NM_PYTHON").unwrap_or_else(|_| "python3".into()),
        webots_script: Some(repo.join("scripts/run_webots_embodiment.py")).filter(|p| p.is_file()),
        missing: Vec::new(),
    };
    if t.mujoco.is_none() {
        t.missing.push(
            "aarnn-mujoco: AARNN_MUJOCO_DIR=<mujoco-3.17.0> cargo build --release --locked -p aarnn-mujoco --features viewer"
                .into(),
        );
    }
    if t.nn_tcp_server.is_none() {
        t.missing.push(
            "nn_tcp_server: cargo build --release --all-features --example nn_tcp_server".into(),
        );
    }
    if t.bridge.is_none() {
        t.missing.push(
            "tcp_aer_ipc_bridge: cargo build --release --locked --all-features --bin tcp_aer_ipc_bridge"
                .into(),
        );
    }
    t
}

/// When a started process counts as ready.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub enum Ready {
    Immediate,
    /// A line of its output contains this text.
    Output(String),
    /// This file exists.
    File(PathBuf),
}

/// One process of a launch.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Step {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub ready: Ready,
}

/// Everything a launch will write and start.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Plan {
    pub dir: PathBuf,
    pub body: String,
    pub engine: Engine,
    pub network: String,
    pub brain_id: String,
    pub port: u16,
    pub mode: Mode,
    pub files: Vec<(PathBuf, String)>,
    pub steps: Vec<Step>,
    pub arm_file: PathBuf,
    pub trace_dir: PathBuf,
    pub notes: Vec<String>,
    pub portability: String,
}

/// A free loopback port.
pub fn free_port() -> Result<u16, String> {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .map_err(|e| format!("no free loopback port: {e}"))
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The sensor names a network binds, in its order (the bindings'
/// `sensor_names`), and the motor names, checked as
/// `scripts/mujoco_bindings.py` checks them: every network label names a
/// body channel once, every core (ungrouped) body sensor is bound, and the
/// outputs are the body's, in order. A network is never resized.
pub fn bound_channels(
    record: &Value,
    net: &NetworkIo,
) -> Result<(Vec<String>, Vec<String>), String> {
    let io = &record["io"];
    let sensors: Vec<&Value> = io["sensors"]
        .as_array()
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let sensor_names: Vec<String> = sensors
        .iter()
        .map(|s| s["name"].as_str().unwrap_or("").to_string())
        .collect();
    let mut neural_s = names(&io["neural_sensory_names"]);
    if neural_s.is_empty() {
        neural_s = sensor_names.clone();
    }
    let outputs = names(&io["output_names"]);
    let mut neural_o = names(&io["neural_output_names"]);
    if neural_o.is_empty() {
        neural_o = outputs.clone();
    }
    let net_s: Vec<String> = net
        .sensory
        .iter()
        .map(|l| l.clone().unwrap_or_default())
        .collect();
    let net_o: Vec<String> = net
        .outputs
        .iter()
        .map(|l| l.clone().unwrap_or_default())
        .collect();
    if net_o != neural_o {
        return Err(format!(
            "the network's {} output labels are not the body's {} motor channels in order; the network is never resized",
            net_o.len(),
            neural_o.len()
        ));
    }
    let index: std::collections::HashMap<&str, usize> = neural_s
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let mut taken = std::collections::HashSet::new();
    let mut bound = Vec::with_capacity(net_s.len());
    for l in &net_s {
        let Some(&i) = index.get(l.as_str()) else {
            return Err(format!("network sensory label {l:?} is not a body channel"));
        };
        if !taken.insert(i) {
            return Err(format!("network sensory label {l:?} appears twice"));
        }
        bound.push(sensor_names.get(i).cloned().unwrap_or_default());
    }
    for (i, s) in sensors.iter().enumerate() {
        if !taken.contains(&i) && s.get("group").is_none_or(Value::is_null) {
            return Err(format!(
                "body sensor {} is not bound; only optional-group sensors may be left out",
                sensor_names[i]
            ));
        }
    }
    Ok((bound, outputs))
}

/// Plan a launch. `check` is the binding check of this network, body and
/// engine; `net` the network's labelled I/O.
#[allow(clippy::too_many_arguments)]
pub fn plan(
    embodiments_dir: &Path,
    session_dir: &Path,
    body: &Embodiment,
    engine: Engine,
    check: &BindingCheck,
    net: &NetworkIo,
    brain: Brain,
    opts: Options,
    tools: &Tools,
) -> Result<Plan, String> {
    if let Some(r) = refusal(engine) {
        return Err(format!("{}: {r}", engine.title()));
    }
    if !check.problems.is_empty() || !check.bindable {
        return Err(format!(
            "the binding check does not pass: {}",
            if check.problems.is_empty() {
                check.summary.clone()
            } else {
                check.problems.join("; ")
            }
        ));
    }
    if check.transfer_blocked {
        return Err("controller transfer to this body is blocked".into());
    }
    if opts.steps > MAX_STEPS {
        return Err(format!("at most {MAX_STEPS} steps"));
    }
    if opts.mode == Mode::Lockstep && opts.steps == 0 {
        return Err("a lock-step run needs a step budget".into());
    }
    let rel = body
        .record
        .as_deref()
        .ok_or_else(|| format!("{} has no body record", body.id))?;
    let record: Value = serde_json::from_str(
        &std::fs::read_to_string(embodiments_dir.join(rel)).map_err(|e| format!("{rel}: {e}"))?,
    )
    .map_err(|e| format!("{rel}: {e}"))?;
    let (bound, outputs) = bound_channels(&record, net)?;
    let io = &record["io"];
    let brain_id = format!("{}_0", body.id);
    let port = free_port()?;
    let host = "127.0.0.1";
    let model_digest = record["digest"].as_str().unwrap_or("").to_string();
    let io_digest = io["digest"].as_str().unwrap_or("").to_string();
    let all_sensors: Vec<String> = io["sensors"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut binding = json!({
        "brain_id": brain_id, "brain_generation": 1,
        "model_digest": model_digest, "io_digest": io_digest,
        "host": host, "port": port,
    });
    if bound != all_sensors {
        binding["sensor_names"] = json!(bound);
    }
    let contract = json!({
        "brain_id": brain_id, "brain_generation": 1,
        "model_digest": model_digest, "io_digest": io_digest,
        "s_names": bound, "o_names": outputs,
        "sensory_base": io["sensory_base"], "output_base": io["output_base"],
    });
    let dir = session_dir.to_path_buf();
    let contract_path = dir.join(format!("{brain_id}.contract.json"));
    let bindings_path = dir.join("mujoco-bindings.json");
    let arm_file = dir.join("neural_runtime_armed");
    let trace_dir = dir.join("trace");
    let mut files = vec![
        (
            contract_path.clone(),
            serde_json::to_string_pretty(&contract).unwrap_or_default() + "\n",
        ),
        (
            bindings_path.clone(),
            serde_json::to_string_pretty(&json!({ brain_id.clone(): binding })).unwrap_or_default()
                + "\n",
        ),
    ];
    let (s, o) = (bound.len().to_string(), outputs.len().to_string());
    let mut steps = Vec::new();
    let mut notes = Vec::new();
    match &brain {
        Brain::Snapshot(file) => {
            let server = tools
                .nn_tcp_server
                .clone()
                .ok_or("nn_tcp_server is not built (see the tools list)")?;
            files.push((
                dir.join(format!("{brain_id}.source.json")),
                serde_json::to_string_pretty(&json!({
                    "network": file.display().to_string(),
                    "scope": "preserved snapshot; no mutation",
                }))
                .unwrap_or_default()
                    + "\n",
            ));
            steps.push(Step {
                name: "brain (nn_tcp_server)".into(),
                program: server,
                args: vec![
                    "--tcp".into(),
                    format!("{host}:{port}"),
                    "--sensory".into(),
                    s,
                    "--output".into(),
                    o,
                    "--network".into(),
                    file.display().to_string(),
                ],
                env: vec![(
                    "NM_AER_REFERENCE_CONTRACT".into(),
                    contract_path.display().to_string(),
                )],
                ready: Ready::Output("listening on".into()),
            });
            notes.push(
                "The network runs in its own brain process from its saved snapshot; the file is not changed."
                    .into(),
            );
        }
        Brain::Ipc(socket) => {
            let bridge = tools
                .bridge
                .clone()
                .ok_or("tcp_aer_ipc_bridge is not built (see the tools list)")?;
            let ready = dir.join(format!("{brain_id}.ready"));
            steps.push(Step {
                name: "brain bridge (tcp_aer_ipc_bridge)".into(),
                program: bridge,
                args: vec![
                    "--listen".into(),
                    format!("{host}:{port}"),
                    "--ipc".into(),
                    socket.display().to_string(),
                    "--sensory".into(),
                    s,
                    "--output".into(),
                    o,
                    "--ready-file".into(),
                    ready.display().to_string(),
                    "--arm-file".into(),
                    arm_file.display().to_string(),
                    "--embodiment-contract".into(),
                    contract_path.display().to_string(),
                ],
                env: Vec::new(),
                ready: Ready::File(ready),
            });
            notes
                .push("The network open in the app drives the body through its IPC socket.".into());
        }
    }
    let lock = opts.mode == Mode::Lockstep;
    let trace_every = opts.trace_every.max(1).to_string();
    match engine {
        Engine::Mujoco => {
            let mujoco = tools
                .mujoco
                .clone()
                .ok_or("aarnn-mujoco is not built (see the tools list)")?;
            let mut args = vec![
                "--robots".into(),
                format!("{}=1", body.id),
                "--assets".into(),
                embodiments_dir.join("generated").display().to_string(),
                "--reference-bindings".into(),
                bindings_path.display().to_string(),
                "--arm-file".into(),
                arm_file.display().to_string(),
                "--output".into(),
                dir.join("mujoco-result.json").display().to_string(),
                "--trace".into(),
                trace_dir.display().to_string(),
                "--trace-every".into(),
                trace_every,
            ];
            if lock {
                args.extend(["--headless".into(), "--lockstep".into()]);
            }
            if opts.steps > 0 {
                args.extend(["--steps".into(), opts.steps.to_string()]);
            }
            steps.push(Step {
                name: "body (aarnn-mujoco)".into(),
                program: mujoco,
                args,
                env: vec![(
                    "NM_AER_REFERENCE_STARTUP_TIMEOUT_MS".into(),
                    "120000".into(),
                )],
                ready: Ready::Output("\"status\":\"ready\"".into()),
            });
        }
        Engine::Webots => {
            let script = tools
                .webots_script
                .clone()
                .ok_or("scripts/run_webots_embodiment.py is missing")?;
            let mut args = vec![
                script.display().to_string(),
                "--robots".into(),
                format!("{}=1", body.id),
                "--control".into(),
                "aarnn".into(),
                "--reference-bindings".into(),
                bindings_path.display().to_string(),
                "--output".into(),
                dir.join("webots").display().to_string(),
                "--no-build".into(),
                "--arm-file".into(),
                arm_file.display().to_string(),
                "--trace".into(),
                trace_dir.display().to_string(),
                "--trace-every".into(),
                trace_every,
                "--steps".into(),
                if opts.steps > 0 {
                    opts.steps.to_string()
                } else {
                    MAX_STEPS.to_string()
                },
            ];
            if lock {
                args.extend(["--headless".into(), "--lockstep".into()]);
            } else {
                args.push("--realtime".into());
            }
            steps.push(Step {
                name: "body (Webots, native controller)".into(),
                program: PathBuf::from(&tools.python),
                args,
                env: Vec::new(),
                ready: Ready::Immediate,
            });
            notes.push(
                "Webots needs WEBOTS_HOME (default /usr/local/webots) and the aarnn-webots controller built with --features native."
                    .into(),
            );
        }
        other => return Err(format!("{}: no launcher", other.title())),
    }
    notes.push(if lock {
        "Lock-step: physics waits for every brain reply, so the brain sees every 2 ms frame.".into()
    } else {
        "Viewer: physics is paced by the wall clock; the trace still pairs each frame's sensors and motor rates."
            .into()
    });
    Ok(Plan {
        dir,
        body: body.id.clone(),
        engine,
        network: net.name.clone(),
        brain_id,
        port,
        mode: opts.mode,
        files,
        steps,
        arm_file,
        trace_dir,
        notes,
        portability: "untested: no check yet shows a network moving between engines".into(),
    })
}

/// Lifecycle of a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Starting,
    Running,
    Stopping,
    Finished,
    Failed,
}

/// What a GUI shows of a session.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Status {
    pub id: String,
    pub body: String,
    pub engine: Engine,
    pub network: String,
    pub mode: Mode,
    pub phase: Phase,
    pub message: String,
    pub started_unix: u64,
    pub log: Vec<String>,
    pub frames_seen: u64,
    pub last_step: Option<u64>,
    pub notes: Vec<String>,
    pub portability: String,
}

struct Shared {
    phase: Phase,
    message: String,
    log: VecDeque<String>,
}

/// A running launch.
pub struct Session {
    pub id: String,
    pub plan: Plan,
    started_unix: u64,
    shared: Arc<Mutex<Shared>>,
    children: Arc<Mutex<Vec<(String, Child)>>>,
    stop: Arc<AtomicBool>,
    trace: Mutex<TraceTail>,
}

const LOG_LINES: usize = 400;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(180);

fn push_log(shared: &Mutex<Shared>, line: String) {
    if let Ok(mut s) = shared.lock() {
        if s.log.len() >= LOG_LINES {
            s.log.pop_front();
        }
        s.log.push_back(line);
    }
}

fn set_phase(shared: &Mutex<Shared>, phase: Phase, message: impl Into<String>) {
    if let Ok(mut s) = shared.lock() {
        s.phase = phase;
        s.message = message.into();
    }
}

fn reader(
    name: String,
    out: impl Read + Send + 'static,
    shared: Arc<Mutex<Shared>>,
    seen: Arc<Mutex<Vec<String>>>,
) {
    let _ = std::thread::Builder::new()
        .name("embody-log".into())
        .spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Ok(mut s) = seen.lock()
                    && s.len() < 256
                {
                    s.push(line.clone());
                }
                push_log(&shared, format!("[{name}] {line}"));
            }
        });
}

fn terminate(children: &mut Vec<(String, Child)>) {
    for (_, c) in children.iter() {
        // Each process leads its own group: signal the group, so helper
        // processes (Webots and its controllers) stop too.
        let _ = Command::new("kill")
            .args(["-TERM", "--", &format!("-{}", c.id())])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline
        && children
            .iter_mut()
            .any(|(_, c)| matches!(c.try_wait(), Ok(None)))
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    for (_, c) in children.iter_mut() {
        if matches!(c.try_wait(), Ok(None)) {
            let _ = c.kill();
        }
        let _ = c.wait();
    }
    children.clear();
}

impl Session {
    /// Write the plan's files and start its processes on a supervisor
    /// thread; returns at once. Progress shows in [`Session::status`].
    pub fn start(id: String, plan: Plan) -> Result<Arc<Session>, String> {
        std::fs::create_dir_all(&plan.dir).map_err(|e| format!("{}: {e}", plan.dir.display()))?;
        for (p, text) in &plan.files {
            std::fs::write(p, text).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        let started_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let session = Arc::new(Session {
            id,
            trace: Mutex::new(TraceTail::new(plan.trace_dir.clone())),
            plan,
            started_unix,
            shared: Arc::new(Mutex::new(Shared {
                phase: Phase::Starting,
                message: "starting".into(),
                log: VecDeque::new(),
            })),
            children: Arc::new(Mutex::new(Vec::new())),
            stop: Arc::new(AtomicBool::new(false)),
        });
        let s = session.clone();
        std::thread::Builder::new()
            .name("embody-session".into())
            .spawn(move || s.supervise())
            .map_err(|e| e.to_string())?;
        Ok(session)
    }

    fn spawn_step(&self, step: &Step, seen: &Arc<Mutex<Vec<String>>>) -> Result<(), String> {
        let mut cmd = Command::new(&step.program);
        cmd.args(&step.args)
            .current_dir(&self.plan.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in &step.env {
            cmd.env(k, v);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("{}: {e} ({})", step.name, step.program.display()))?;
        if let Some(o) = child.stdout.take() {
            reader(step.name.clone(), o, self.shared.clone(), seen.clone());
        }
        if let Some(e) = child.stderr.take() {
            reader(step.name.clone(), e, self.shared.clone(), seen.clone());
        }
        if let Ok(mut c) = self.children.lock() {
            c.push((step.name.clone(), child));
        }
        Ok(())
    }

    fn wait_ready(&self, step: &Step, seen: &Mutex<Vec<String>>) -> Result<(), String> {
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        loop {
            if self.stop.load(Ordering::Relaxed) {
                return Err("stopped".into());
            }
            let ok = match &step.ready {
                Ready::Immediate => true,
                Ready::File(p) => p.exists(),
                Ready::Output(text) => seen
                    .lock()
                    .is_ok_and(|s| s.iter().any(|l| l.contains(text.as_str()))),
            };
            if ok {
                return Ok(());
            }
            if let Some(code) = self.exited(&step.name) {
                return Err(format!("{} exited during startup ({code})", step.name));
            }
            if Instant::now() > deadline {
                return Err(format!(
                    "{} not ready after {} s",
                    step.name,
                    STARTUP_TIMEOUT.as_secs()
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn exited(&self, name: &str) -> Option<String> {
        let mut c = self.children.lock().ok()?;
        let (_, child) = c.iter_mut().find(|(n, _)| n == name)?;
        match child.try_wait() {
            Ok(Some(st)) => Some(st.to_string()),
            _ => None,
        }
    }

    fn fail(&self, message: String) {
        set_phase(&self.shared, Phase::Failed, message);
        if let Ok(mut c) = self.children.lock() {
            terminate(&mut c);
        }
    }

    fn supervise(&self) {
        for step in &self.plan.steps {
            set_phase(
                &self.shared,
                Phase::Starting,
                format!("starting {}", step.name),
            );
            let seen = Arc::new(Mutex::new(Vec::new()));
            if let Err(e) = self
                .spawn_step(step, &seen)
                .and_then(|_| self.wait_ready(step, &seen))
            {
                self.fail(e);
                return;
            }
        }
        if let Err(e) = std::fs::write(&self.plan.arm_file, b"armed\n") {
            self.fail(format!("arm file: {e}"));
            return;
        }
        set_phase(&self.shared, Phase::Running, "running");
        let body = self
            .plan
            .steps
            .last()
            .map(|s| s.name.clone())
            .unwrap_or_default();
        loop {
            if self.stop.load(Ordering::Relaxed) {
                set_phase(&self.shared, Phase::Stopping, "stopping");
                if let Ok(mut c) = self.children.lock() {
                    terminate(&mut c);
                }
                set_phase(&self.shared, Phase::Finished, "stopped");
                return;
            }
            // The run ends when the body process ends.
            if let Some(code) = self.exited(&body) {
                if let Ok(mut c) = self.children.lock() {
                    terminate(&mut c);
                }
                set_phase(
                    &self.shared,
                    Phase::Finished,
                    format!("body finished ({code})"),
                );
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// Ask the session to stop (processes get SIGTERM, then SIGKILL).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn status(&self) -> Status {
        let (phase, message, log) = self
            .shared
            .lock()
            .map(|s| (s.phase, s.message.clone(), s.log.iter().cloned().collect()))
            .unwrap_or((Phase::Failed, "state poisoned".into(), Vec::new()));
        let (frames_seen, last_step) = self
            .trace
            .lock()
            .map(|t| (t.frames_seen, t.frames.back().map(|f| f.step)))
            .unwrap_or((0, None));
        Status {
            id: self.id.clone(),
            body: self.plan.body.clone(),
            engine: self.plan.engine,
            network: self.plan.network.clone(),
            mode: self.plan.mode,
            phase,
            message,
            started_unix: self.started_unix,
            log,
            frames_seen,
            last_step,
            notes: self.plan.notes.clone(),
            portability: self.plan.portability.clone(),
        }
    }

    /// Read new trace frames; return those after step `after` (at most
    /// `max`, the latest).
    pub fn frames(&self, after: Option<u64>, max: usize) -> Vec<Frame> {
        let Ok(mut t) = self.trace.lock() else {
            return Vec::new();
        };
        t.poll();
        let all: Vec<&Frame> = t
            .frames
            .iter()
            .filter(|f| after.is_none_or(|a| f.step > a))
            .collect();
        let skip = all.len().saturating_sub(max);
        all.into_iter().skip(skip).cloned().collect()
    }

    pub fn finished(&self) -> bool {
        self.shared
            .lock()
            .is_ok_and(|s| matches!(s.phase, Phase::Finished | Phase::Failed))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Ok(mut c) = self.children.lock() {
            terminate(&mut c);
        }
    }
}

/// One traced frame: the robot and the brain's I/O at the same step.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub step: u64,
    pub time_s: f64,
    /// Body positions (world, m), body 1 first.
    pub bodies: Vec<[f64; 3]>,
    /// Sensor values sent to the brain this frame.
    pub sensors: Vec<f64>,
    /// Motor rates received from the brain.
    pub motors: Vec<f64>,
    pub applied_spikes: Option<u64>,
}

impl Frame {
    pub fn from_trace(v: &Value) -> Option<Frame> {
        let f = |v: &Value| -> Vec<f64> {
            v.as_array()
                .map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0)).collect())
                .unwrap_or_default()
        };
        Some(Frame {
            step: v.get("step")?.as_u64()?,
            time_s: v["time_s"].as_f64().unwrap_or(0.0),
            bodies: v["body_xyz"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|p| {
                            let p = p.as_array()?;
                            Some([
                                p.first()?.as_f64()?,
                                p.get(1)?.as_f64()?,
                                p.get(2)?.as_f64()?,
                            ])
                        })
                        .collect()
                })
                .unwrap_or_default(),
            sensors: f(&v["sensors"]),
            motors: f(&v["motor_rates"]),
            applied_spikes: v["applied_spikes"].as_u64(),
        })
    }
}

/// Frames kept for the co-view.
const FRAMES_KEPT: usize = 4000;

/// Reads a growing trace (`DIR/*.jsonl`) incrementally.
pub struct TraceTail {
    dir: PathBuf,
    file: Option<PathBuf>,
    offset: u64,
    partial: String,
    pub frames: VecDeque<Frame>,
    pub frames_seen: u64,
}

impl TraceTail {
    pub fn new(dir: PathBuf) -> Self {
        TraceTail {
            dir,
            file: None,
            offset: 0,
            partial: String::new(),
            frames: VecDeque::new(),
            frames_seen: 0,
        }
    }

    /// Read what was appended since the last call (at most 64 MiB a call).
    pub fn poll(&mut self) {
        if self.file.is_none() {
            self.file = std::fs::read_dir(&self.dir).ok().and_then(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .find(|p| p.extension().is_some_and(|x| x == "jsonl"))
            });
        }
        let Some(path) = &self.file else { return };
        let Ok(mut f) = std::fs::File::open(path) else {
            return;
        };
        let len = f.metadata().map(|m| m.len()).unwrap_or(0);
        if len <= self.offset {
            return;
        }
        let take = (len - self.offset).min(64 << 20);
        if f.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut buf = vec![0u8; take as usize];
        if f.read_exact(&mut buf).is_err() {
            return;
        }
        self.offset += take;
        self.partial.push_str(&String::from_utf8_lossy(&buf));
        let text = std::mem::take(&mut self.partial);
        let (complete, rest) = match text.rfind('\n') {
            Some(i) => (&text[..i], &text[i + 1..]),
            None => ("", text.as_str()),
        };
        for line in complete.split('\n') {
            if line.trim().is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(line)
                && let Some(fr) = Frame::from_trace(&v)
            {
                self.frames_seen += 1;
                if self.frames.len() >= FRAMES_KEPT {
                    self.frames.pop_front();
                }
                self.frames.push_back(fr);
            }
        }
        self.partial = rest.to_string();
    }
}

/// A session directory: `$XDG_RUNTIME_DIR` (else the temporary directory)
/// `/aarnn-embody/<id>`.
pub fn session_dir(id: &str) -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("aarnn-embody").join(id)
}

/// A session id from the time and a random suffix.
pub fn new_id() -> String {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{t:x}-{:08x}", fastrand::u32(..))
}

/// The Embody form: body, engine and run options. Assistants propose
/// values through the same diff hook as the other forms.
pub fn embody_form(bodies: &[Embodiment]) -> super::form::FormSchema {
    use super::form::{FieldKind, FormBlock, FormField, FormSchema, choice};
    let body_opts: Vec<(String, String)> = bodies
        .iter()
        .map(|b| (b.id.clone(), b.id.clone()))
        .collect();
    let opts: Vec<(&str, &str)> = body_opts
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let engines: Vec<(String, String)> = Engine::ALL
        .iter()
        .map(|e| {
            (
                serde_json::to_value(e)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_string))
                    .unwrap_or_default(),
                e.title().to_string(),
            )
        })
        .collect();
    let engine_opts: Vec<(&str, &str)> = engines
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let steps = FormField {
        key: "steps".into(),
        title: "Physics steps (2 ms; 0 = until stopped)".into(),
        kind: FieldKind::Integer,
        unit: None,
        default: json!(0),
        min: Some(0.0),
        max: Some(MAX_STEPS as f64),
        options: Vec::new(),
        scannable: false,
        description: "A lock-step run needs a budget".into(),
    };
    let trace = FormField {
        key: "trace_every".into(),
        title: "Trace every n-th frame".into(),
        kind: FieldKind::Integer,
        unit: None,
        default: json!(5),
        min: Some(1.0),
        max: Some(1000.0),
        options: Vec::new(),
        scannable: false,
        description: String::new(),
    };
    FormSchema {
        id: "embody".into(),
        title: "Embody".into(),
        blocks: vec![FormBlock {
            key: "embody".into(),
            title: "Body, engine and run".into(),
            group: "Embody".into(),
            group_order: 0,
            ui_element: "block_single".into(),
            description: "Simulated engines launch; the real hexapod is armed only on the robot"
                .into(),
            fields: vec![
                choice(
                    "body",
                    "Body",
                    opts.first().map(|o| o.0).unwrap_or(""),
                    &opts,
                ),
                choice("engine", "Engine", "mujoco", &engine_opts),
                choice(
                    "mode",
                    "Mode",
                    "viewer",
                    &[
                        ("viewer", "Viewer window (wall clock)"),
                        ("lockstep", "Lock-step (headless)"),
                    ],
                ),
                steps,
                trace,
            ],
            variants: Vec::new(),
        }],
    }
}

/// Launch options from Embody form values.
pub fn options_from(values: &Value) -> Options {
    let b = &values["embody"];
    Options {
        mode: if b["mode"].as_str() == Some("lockstep") {
            Mode::Lockstep
        } else {
            Mode::Viewer
        },
        steps: b["steps"].as_u64().unwrap_or(0).min(MAX_STEPS),
        trace_every: b["trace_every"].as_u64().unwrap_or(5).clamp(1, 1000) as u32,
    }
}
