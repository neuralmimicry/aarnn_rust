// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Experiment chat window: describe an experiment in plain English, review
//! the assistant's proposed form changes, confirm the estimate and run it.
//!
//! The window talks to the web UI's agent routes (`/api/agentic/*` and
//! `/api/experiments/*`), so the same tool registry, scopes, approval gates
//! and audit apply as in the web chat and over MCP. Requests run on a worker
//! thread; the UI thread only queues commands on a bounded channel and
//! drains replies, so a slow model or server never stalls a frame. Progress
//! is polled on a separate thread per experiment. Real-robot runs need an
//! approval given in the web UI and are not offered here.
//!
//! `NM_AARNN_API_BASE` (default `http://127.0.0.1:8080`) and
//! `NM_AARNN_API_TOKEN_FILE` or `NM_AARNN_API_TOKEN` select the server;
//! `NM_UI_EXPERIMENT_CHAT=0` hides the launcher (for video captures).

use eframe::egui;
use serde_json::{Value, json};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Work for the worker thread.
enum Command {
    Load,
    Send(String),
    Edit(Value),
    Decide { proposal: String, accept: bool },
    Run { digest: String },
    Cancel(String),
    NewChat,
}

/// What the worker threads report back.
enum Reply {
    Config(bool),
    State(Value),
    Turn(Value),
    Submitted(String),
    Status(Value),
    Results(Value),
    Notice(String),
    /// One command finished.
    Done,
}

/// The web UI's agent API, called from worker threads only.
#[derive(Clone)]
struct Api {
    client: reqwest::blocking::Client,
    base: String,
    token: Option<String>,
    session: String,
}

fn new_session() -> String {
    format!("desktop-{:016x}", fastrand::u64(..))
}

impl Api {
    fn from_env() -> Result<Self, String> {
        let base = std::env::var("NM_AARNN_API_BASE")
            .ok()
            .map(|v| v.trim().trim_end_matches('/').to_string())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8080".into());
        let token = std::env::var("NM_AARNN_API_TOKEN_FILE")
            .ok()
            .and_then(|path| std::fs::read_to_string(path.trim()).ok())
            .or_else(|| std::env::var("NM_AARNN_API_TOKEN").ok())
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        // A chat turn waits for the model (Gail's own timeout is shorter).
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(180))
            .build()
            .map_err(|e| format!("experiment chat: {e}"))?;
        Ok(Self {
            client,
            base,
            token,
            session: new_session(),
        })
    }

    fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, String> {
        let mut request = self.client.request(method, format!("{}{path}", self.base));
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .map_err(|e| format!("cannot reach the AARNN server at {}: {e}", self.base))?;
        let status = response.status();
        let value: Value =
            serde_json::from_str(&response.text().unwrap_or_default()).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(value);
        }
        Err(value
            .pointer("/error/message")
            .or_else(|| value.get("error"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("request failed ({status})")))
    }

    fn chat_path(&self) -> String {
        format!("/api/agentic/chat/{}", self.session)
    }
}

/// Polls one experiment until it ends, then fetches its results.
fn follow(api: Api, id: String, replies: Sender<Reply>, ctx: egui::Context) {
    let send = move |reply: Reply| {
        let _ = replies.send(reply);
        ctx.request_repaint();
    };
    let spawned = std::thread::Builder::new()
        .name("nm-experiment-follow".into())
        .spawn(move || {
            loop {
                let status = match api.call(
                    reqwest::Method::GET,
                    &format!("/api/experiments/{id}"),
                    None,
                ) {
                    Ok(outcome) => outcome.get("value").cloned().unwrap_or(Value::Null),
                    Err(error) => {
                        send(Reply::Notice(error));
                        return;
                    }
                };
                let finished = matches!(
                    status.get("state").and_then(Value::as_str),
                    Some("completed" | "failed" | "cancelled") | None
                );
                send(Reply::Status(status));
                if finished {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            match api.call(
                reqwest::Method::GET,
                &format!("/api/experiments/{id}/results"),
                None,
            ) {
                Ok(outcome) => send(Reply::Results(
                    outcome.get("value").cloned().unwrap_or(Value::Null),
                )),
                Err(error) => send(Reply::Notice(error)),
            }
        });
    if let Err(error) = spawned {
        eprintln!("[experiment-chat] cannot follow the experiment: {error}");
    }
}

/// Handles one command on the worker thread.
fn handle(
    api: &mut Api,
    command: Command,
    send: &dyn Fn(Reply),
    follow_with: &dyn Fn(&Api, String),
) {
    use reqwest::Method;
    let chat = api.chat_path();
    let refreshed = |api: &Api| {
        api.call(Method::GET, &api.chat_path(), None)
            .map(Reply::State)
    };
    let result = match command {
        Command::Load => api
            .call(Method::GET, "/api/agentic/chat", None)
            .and_then(|config| {
                send(Reply::Config(
                    config
                        .get("enabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                ));
                refreshed(api)
            }),
        Command::Send(message) => api
            .call(Method::POST, &chat, Some(&json!({ "message": message })))
            .map(Reply::Turn),
        Command::Edit(value) => api
            .call(
                Method::PUT,
                &format!("{chat}/form"),
                Some(&json!({ "value": value })),
            )
            .and_then(|_| refreshed(api)),
        Command::Decide { proposal, accept } => api
            .call(
                Method::POST,
                &format!("{chat}/{}", if accept { "accept" } else { "reject" }),
                Some(&json!({ "proposal_id": proposal })),
            )
            .and_then(|_| refreshed(api)),
        Command::Run { digest } => {
            let key = format!("{}-{}", api.session, digest.get(7..23).unwrap_or(&digest));
            api.call(
                Method::POST,
                &format!("{chat}/run"),
                Some(&json!({ "confirm_estimate_digest": digest, "idempotency_key": key })),
            )
            .map(|receipt| {
                if let Some(id) = receipt
                    .pointer("/value/experiment_id")
                    .and_then(Value::as_str)
                {
                    follow_with(api, id.to_string());
                }
                Reply::Submitted(
                    receipt
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("Submitted.")
                        .to_string(),
                )
            })
            .or_else(|error| {
                // The estimate may have moved (calibration, edits): show
                // the error and the current form and estimate.
                send(Reply::Notice(error));
                refreshed(api)
            })
        }
        Command::Cancel(id) => api
            .call(Method::POST, &format!("/api/experiments/{id}/cancel"), None)
            .map(|outcome| {
                Reply::Notice(
                    outcome
                        .get("text")
                        .and_then(Value::as_str)
                        .unwrap_or("Cancelling.")
                        .to_string(),
                )
            }),
        Command::NewChat => {
            let _ = api.call(Method::DELETE, &chat, None);
            api.session = new_session();
            refreshed(api)
        }
    };
    send(result.unwrap_or_else(Reply::Notice));
}

struct Worker {
    commands: SyncSender<Command>,
    replies: Receiver<Reply>,
}

fn spawn_worker(ctx: egui::Context) -> Worker {
    let (commands, inbox) = mpsc::sync_channel::<Command>(4);
    let (outbox, replies) = mpsc::channel::<Reply>();
    let spawned = std::thread::Builder::new()
        .name("nm-experiment-chat".into())
        .spawn(move || {
            let send = |reply: Reply| {
                let _ = outbox.send(reply);
                ctx.request_repaint();
            };
            let follow_with =
                |api: &Api, id: String| follow(api.clone(), id, outbox.clone(), ctx.clone());
            let mut api = match Api::from_env() {
                Ok(api) => api,
                Err(error) => {
                    send(Reply::Notice(error));
                    send(Reply::Done);
                    return;
                }
            };
            for command in inbox {
                handle(&mut api, command, &send, &follow_with);
                send(Reply::Done);
            }
        });
    if let Err(error) = spawned {
        eprintln!("[experiment-chat] cannot start the worker: {error}");
    }
    Worker { commands, replies }
}

#[derive(Default)]
struct Panel {
    open: bool,
    worker: Option<Worker>,
    enabled: bool,
    /// Commands queued and not yet finished.
    pending: usize,
    entries: Vec<(String, String)>,
    input: String,
    form: Value,
    form_text: String,
    estimate: Option<Value>,
    estimate_text: Option<String>,
    confirm: bool,
    status: Option<Value>,
    results: Option<Value>,
}

static PANEL: OnceLock<Mutex<Panel>> = OnceLock::new();

fn launcher_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        !std::env::var("NM_UI_EXPERIMENT_CHAT")
            .is_ok_and(|v| matches!(v.trim(), "0" | "false" | "off" | "no"))
    })
}

/// Draws the launcher button and, when open, the chat window.
pub(super) fn show(ctx: &egui::Context) {
    if !launcher_enabled() {
        return;
    }
    let panel = PANEL.get_or_init(|| Mutex::new(Panel::default()));
    let mut panel = panel.lock().unwrap_or_else(|p| p.into_inner());
    panel.draw(ctx);
}

fn short(value: &Value) -> String {
    if value.is_null() {
        return "∅".into();
    }
    let text = value.to_string();
    if text.chars().count() > 80 {
        format!("{}…", text.chars().take(79).collect::<String>())
    } else {
        text
    }
}

impl Panel {
    fn draw(&mut self, ctx: &egui::Context) {
        egui::Area::new(egui::Id::new("nm_experiment_chat_launcher"))
            .anchor(egui::Align2::RIGHT_BOTTOM, [-12.0, -40.0])
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                if ui.button("Experiment chat").clicked() {
                    self.open = !self.open;
                }
            });
        self.drain();
        if !self.open {
            return;
        }
        if self.worker.is_none() {
            self.worker = Some(spawn_worker(ctx.clone()));
            self.queue(Command::Load);
        }
        let mut open = self.open;
        egui::Window::new("Experiment chat")
            .open(&mut open)
            .default_size([520.0, 640.0])
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("nm_experiment_chat_body")
                    .show(ui, |ui| self.contents(ui));
            });
        self.open = open;
    }

    fn notice(&mut self, text: impl Into<String>) {
        self.entries.push(("notice".into(), text.into()));
    }

    fn queue(&mut self, command: Command) {
        let Some(worker) = &self.worker else {
            return;
        };
        match worker.commands.try_send(command) {
            Ok(()) => self.pending += 1,
            Err(TrySendError::Full(_)) => self.notice("Still working on the previous request."),
            Err(TrySendError::Disconnected(_)) => {
                self.worker = None;
                self.pending = 0;
                self.notice("The chat worker stopped; close and reopen the window.");
            }
        }
    }

    fn drain(&mut self) {
        let replies: Vec<Reply> = match &self.worker {
            Some(worker) => worker.replies.try_iter().collect(),
            None => return,
        };
        for reply in replies {
            self.apply(reply);
        }
    }

    fn apply(&mut self, reply: Reply) {
        match reply {
            Reply::Config(enabled) => {
                self.enabled = enabled;
                self.entries.push((
                    "assistant".into(),
                    if enabled {
                        "Tell me the experiment you want in plain English. I will put it on the form for you to check; nothing runs until you confirm the estimate."
                    } else {
                        "The assistant is not configured on this server. You can still edit the experiment JSON below and run it."
                    }
                    .into(),
                ));
            }
            Reply::State(state) => {
                for entry in state["entries"].as_array().into_iter().flatten() {
                    self.push_entry(entry);
                }
                self.set_form(&state);
            }
            Reply::Turn(turn) => {
                // The first entry is the person's message, shown already.
                for entry in turn["entries"].as_array().into_iter().flatten().skip(1) {
                    self.push_entry(entry);
                }
                self.set_form(&turn);
            }
            Reply::Submitted(text) => {
                self.status = None;
                self.results = None;
                self.notice(text);
            }
            Reply::Status(status) => self.status = Some(status),
            Reply::Results(results) => self.results = Some(results),
            Reply::Notice(text) => self.notice(text),
            Reply::Done => self.pending = self.pending.saturating_sub(1),
        }
    }

    fn push_entry(&mut self, entry: &Value) {
        let role = entry["role"].as_str().unwrap_or("notice").to_string();
        let text = entry["text"].as_str().unwrap_or_default();
        let text = if role == "tool" {
            let mark = if entry["ok"] == json!(false) {
                "✗"
            } else {
                "✓"
            };
            format!(
                "{mark} {}: {text}",
                entry["tool"].as_str().unwrap_or("tool")
            )
        } else {
            text.to_string()
        };
        self.entries.push((role, text));
    }

    fn set_form(&mut self, state: &Value) {
        self.form = state["form"].clone();
        self.form_text = serde_json::to_string_pretty(&self.form["value"]).unwrap_or_default();
        self.estimate = Some(state["estimate"].clone()).filter(|e| !e.is_null());
        self.estimate_text = state["estimate_text"].as_str().map(str::to_string);
        self.confirm = false;
    }

    fn contents(&mut self, ui: &mut egui::Ui) {
        let busy = self.pending > 0;
        let warn = ui.visuals().warn_fg_color;
        egui::ScrollArea::vertical()
            .id_salt("nm_experiment_chat_log")
            .max_height(240.0)
            .stick_to_bottom(true)
            .show(ui, |ui| {
                for (role, text) in &self.entries {
                    match role.as_str() {
                        "user" => ui.label(egui::RichText::new(format!("You: {text}")).strong()),
                        "assistant" => ui.label(text),
                        "tool" => ui.small(text),
                        _ => ui.colored_label(warn, text),
                    };
                }
                if busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Working…");
                    });
                }
            });
        ui.separator();
        ui.add(
            egui::TextEdit::multiline(&mut self.input)
                .desired_rows(2)
                .desired_width(f32::INFINITY)
                .hint_text("Describe the experiment in plain English"),
        );
        ui.horizontal(|ui| {
            let can_send = !busy && self.enabled && !self.input.trim().is_empty();
            if ui
                .add_enabled(can_send, egui::Button::new("Send"))
                .clicked()
            {
                let message = std::mem::take(&mut self.input).trim().to_string();
                self.entries.push(("user".into(), message.clone()));
                self.queue(Command::Send(message));
            }
            if ui
                .add_enabled(!busy, egui::Button::new("New chat"))
                .clicked()
            {
                self.entries.clear();
                self.status = None;
                self.results = None;
                self.queue(Command::NewChat);
            }
        });
        ui.separator();
        egui::CollapsingHeader::new("Experiment form")
            .default_open(true)
            .show(ui, |ui| self.form_ui(ui, busy));
        ui.separator();
        self.run_ui(ui, busy);
        self.progress_ui(ui);
        self.results_ui(ui);
    }

    fn form_ui(&mut self, ui: &mut egui::Ui, busy: bool) {
        let version = self.form["version"].as_u64().unwrap_or(0);
        ui.label(format!("Version {version}"));
        if let Some(pending) = Some(self.form["pending"].clone()).filter(|p| !p.is_null()) {
            let id = pending["id"].as_str().unwrap_or_default().to_string();
            ui.label(format!(
                "Proposed change: {}",
                pending["rationale"].as_str().unwrap_or("(no reason given)")
            ));
            for change in pending["changes"].as_array().into_iter().flatten().take(40) {
                ui.monospace(format!(
                    "{}: {} → {}",
                    change["path"].as_str().unwrap_or("/"),
                    short(&change["before"]),
                    short(&change["after"])
                ));
            }
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(!busy, egui::Button::new("Accept change"))
                    .clicked()
                {
                    self.queue(Command::Decide {
                        proposal: id.clone(),
                        accept: true,
                    });
                }
                if ui.add_enabled(!busy, egui::Button::new("Reject")).clicked() {
                    self.queue(Command::Decide {
                        proposal: id,
                        accept: false,
                    });
                }
            });
        }
        let visuals = ui.visuals().clone();
        for issue in self.form["report"]["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .take(12)
        {
            let color = match issue["severity"].as_str() {
                Some("error") => visuals.error_fg_color,
                Some("warning") => visuals.warn_fg_color,
                _ => visuals.text_color(),
            };
            ui.colored_label(
                color,
                format!(
                    "{}: {}",
                    issue["path"].as_str().unwrap_or("/"),
                    issue["message"].as_str().unwrap_or_default()
                ),
            );
        }
        egui::CollapsingHeader::new("Edit the experiment JSON").show(ui, |ui| {
            ui.add(
                egui::TextEdit::multiline(&mut self.form_text)
                    .code_editor()
                    .desired_rows(12)
                    .desired_width(f32::INFINITY),
            );
            if ui
                .add_enabled(!busy, egui::Button::new("Save edits"))
                .clicked()
            {
                match serde_json::from_str::<Value>(&self.form_text) {
                    Ok(value) => self.queue(Command::Edit(value)),
                    Err(error) => self.notice(format!("The JSON does not parse: {error}")),
                }
            }
        });
    }

    fn run_ui(&mut self, ui: &mut egui::Ui, busy: bool) {
        let valid = self.form["report"]["valid"].as_bool().unwrap_or(false);
        let pending = !self.form["pending"].is_null();
        let estimate = match self.estimate.clone() {
            Some(estimate) if valid && !pending => estimate,
            _ => {
                ui.label(if pending {
                    "Accept or reject the proposed change first."
                } else {
                    "The estimate appears when the form is valid."
                });
                return;
            }
        };
        ui.label(format!(
            "Estimate: {}",
            self.estimate_text.as_deref().unwrap_or_default()
        ));
        if self.form["value"]["embodiment"]["engine"].as_str() == Some("real_hexapod") {
            let warn = ui.visuals().warn_fg_color;
            ui.colored_label(
                warn,
                "Runs on the real hexapod need your approval in the AARNN web UI, with the robot's own arm/disarm and emergency stop; they cannot be started from here.",
            );
            return;
        }
        let runs = estimate["runs"].as_u64().unwrap_or(0);
        let credits = estimate["credits"].as_f64().unwrap_or(0.0);
        let digest = estimate["digest"].as_str().unwrap_or_default().to_string();
        if !self.confirm {
            let label = format!("Run ({runs} runs, {credits:.4} credits)…");
            if ui
                .add_enabled(!busy && !digest.is_empty(), egui::Button::new(label))
                .clicked()
            {
                self.confirm = true;
            }
            return;
        }
        ui.label(format!(
            "Start {runs} run(s) for about {credits:.4} credits?"
        ));
        ui.horizontal(|ui| {
            if ui
                .add_enabled(!busy, egui::Button::new("Confirm and run"))
                .clicked()
            {
                self.confirm = false;
                self.queue(Command::Run { digest });
            }
            if ui.button("Back").clicked() {
                self.confirm = false;
            }
        });
    }

    fn progress_ui(&mut self, ui: &mut egui::Ui) {
        let Some(status) = self.status.clone() else {
            return;
        };
        ui.separator();
        let state = status["state"].as_str().unwrap_or("queued");
        ui.add(
            egui::ProgressBar::new(status["fraction_done"].as_f64().unwrap_or(0.0) as f32).text(
                format!(
                    "{}: {state}, {}/{} runs",
                    status["id"].as_str().unwrap_or_default(),
                    status["runs_done"],
                    status["runs_total"]
                ),
            ),
        );
        if matches!(state, "queued" | "running" | "analysing")
            && ui.button("Cancel experiment").clicked()
        {
            let id = status["id"].as_str().unwrap_or_default().to_string();
            self.queue(Command::Cancel(id));
        }
    }

    fn results_ui(&self, ui: &mut egui::Ui) {
        let Some(results) = &self.results else {
            return;
        };
        ui.separator();
        ui.strong(format!(
            "Results: {}",
            results["status"]["title"].as_str().unwrap_or_default()
        ));
        ui.label(results["summary"].as_str().unwrap_or("No summary."));
        for (name, analysis) in results["analyses"].as_object().into_iter().flatten() {
            if analysis["type"] != "scan_curve" {
                continue;
            }
            let points: Vec<(f64, f64)> = analysis["points"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| Some((p["x"].as_f64()?, p["y"].as_f64()?)))
                .collect();
            ui.label(format!(
                "{name}: {} against {}",
                analysis["measure"].as_str().unwrap_or("value"),
                analysis["axis"].as_str().unwrap_or("x")
            ));
            curve(ui, &points);
        }
    }
}

/// A small line plot of a scan curve.
fn curve(ui: &mut egui::Ui, points: &[(f64, f64)]) {
    if points.is_empty() {
        return;
    }
    let mut sorted = points.to_vec();
    sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (x0, x1) = (sorted[0].0, sorted[sorted.len() - 1].0);
    let (y0, y1) = sorted
        .iter()
        .fold((0.0f64, f64::MIN), |(lo, hi), p| (lo.min(p.1), hi.max(p.1)));
    let width = ui.available_width().min(480.0);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 160.0), egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let line_color = ui.visuals().selection.bg_fill;
    let axis_color = ui.visuals().weak_text_color();
    let plot = rect.shrink2(egui::vec2(36.0, 14.0));
    let map = |(x, y): (f64, f64)| {
        egui::pos2(
            plot.left() + ((x - x0) / (x1 - x0).max(f64::EPSILON)) as f32 * plot.width(),
            plot.bottom() - ((y - y0) / (y1 - y0).max(f64::EPSILON)) as f32 * plot.height(),
        )
    };
    let axis = egui::Stroke::new(1.0, axis_color);
    painter.line_segment([plot.left_bottom(), plot.right_bottom()], axis);
    painter.line_segment([plot.left_bottom(), plot.left_top()], axis);
    let line: Vec<egui::Pos2> = sorted.iter().copied().map(map).collect();
    for p in &line {
        painter.circle_filled(*p, 3.0, line_color);
    }
    painter.add(egui::Shape::line(line, egui::Stroke::new(2.0, line_color)));
    let font = egui::FontId::proportional(10.0);
    painter.text(
        plot.left_top() - egui::vec2(4.0, 0.0),
        egui::Align2::RIGHT_TOP,
        format!("{y1:.3}"),
        font.clone(),
        axis_color,
    );
    painter.text(
        plot.left_bottom() + egui::vec2(0.0, 2.0),
        egui::Align2::CENTER_TOP,
        format!("{x0:.3}"),
        font.clone(),
        axis_color,
    );
    painter.text(
        plot.right_bottom() + egui::vec2(0.0, 2.0),
        egui::Align2::CENTER_TOP,
        format!("{x1:.3}"),
        font,
        axis_color,
    );
}
