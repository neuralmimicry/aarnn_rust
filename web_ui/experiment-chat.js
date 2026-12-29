// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Experiment chat: describe an experiment in plain English, review the
// assistant's proposed changes to the experiment form, see the server's
// cost estimate, and press Run. The assistant never runs anything; Run is
// bound to the estimate shown. All text from the server is inserted as
// text (never as HTML). Requests are asynchronous; the page never waits on
// a simulation.
(function () {
  "use strict";

  const SESSION_KEY = "nm-experiment-chat-session";
  const state = {
    session: null,
    open: false,
    busy: false,
    enabled: false,
    form: null,
    estimate: null,
    events: null,
  };

  function sessionId() {
    let id = sessionStorage.getItem(SESSION_KEY);
    if (!id) {
      const bytes = new Uint8Array(12);
      crypto.getRandomValues(bytes);
      id = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
      sessionStorage.setItem(SESSION_KEY, id);
    }
    return id;
  }

  function el(tag, attrs, ...children) {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(attrs || {})) {
      if (key === "class") node.className = value;
      else if (key === "text") node.textContent = value;
      else if (key.startsWith("on")) node.addEventListener(key.slice(2), value);
      else node.setAttribute(key, value);
    }
    for (const child of children) {
      if (child == null) continue;
      node.append(child instanceof Node ? child : document.createTextNode(String(child)));
    }
    return node;
  }

  async function api(method, path, body) {
    const init = { method, headers: { Accept: "application/json" }, credentials: "same-origin" };
    if (body !== undefined) {
      init.headers["Content-Type"] = "application/json";
      init.body = JSON.stringify(body);
    }
    const res = await fetch(path, init);
    let data = null;
    try {
      data = res.status === 204 ? null : await res.json();
    } catch (_) {
      data = null;
    }
    if (!res.ok) {
      const message =
        (data && data.error && (data.error.message || data.error)) || `request failed (${res.status})`;
      const error = new Error(typeof message === "string" ? message : JSON.stringify(message));
      error.status = res.status;
      throw error;
    }
    return data;
  }

  // ----- layout -----------------------------------------------------------

  const style = el("style", {
    text: `
.nmx-launch{position:fixed;right:18px;bottom:18px;z-index:9000;background:var(--nm-accent,#e35528);color:#fff;border:0;border-radius:22px;padding:10px 16px;font:600 14px system-ui,sans-serif;box-shadow:0 8px 24px rgba(0,0,0,.35);cursor:pointer}
.nmx-panel{position:fixed;right:18px;bottom:70px;z-index:9001;width:min(560px,calc(100vw - 36px));height:min(760px,calc(100vh - 100px));display:none;flex-direction:column;background:var(--nm-bg-1,#1b2833);color:var(--nm-ink,#f2efeb);border:1px solid var(--nm-border,rgba(255,255,255,.14));border-radius:14px;box-shadow:var(--nm-shadow,0 24px 55px rgba(5,9,12,.42));font:14px/1.45 system-ui,sans-serif;overflow:hidden}
.nmx-panel.nmx-open{display:flex}
.nmx-head{display:flex;align-items:center;justify-content:space-between;padding:10px 14px;background:var(--nm-bg-2,#263846);border-bottom:1px solid var(--nm-border,rgba(255,255,255,.14))}
.nmx-head h2{margin:0;font-size:15px}
.nmx-body{flex:1;overflow:auto;padding:10px 14px;display:flex;flex-direction:column;gap:10px}
.nmx-msg{padding:8px 10px;border-radius:10px;max-width:92%;white-space:pre-wrap;word-break:break-word}
.nmx-user{align-self:flex-end;background:var(--nm-bg-3,#314654)}
.nmx-assistant{align-self:flex-start;background:var(--nm-surface-strong,rgba(38,56,70,.9))}
.nmx-tool{align-self:flex-start;font-size:12px;color:var(--nm-muted,#d8d2ca)}
.nmx-notice{align-self:center;font-size:12px;color:var(--nm-warn,#ffd28f)}
.nmx-card{border:1px solid var(--nm-border,rgba(255,255,255,.14));border-radius:10px;padding:10px;background:var(--nm-surface-soft,rgba(27,40,51,.82))}
.nmx-card h3{margin:0 0 6px;font-size:13px;text-transform:uppercase;letter-spacing:.04em;color:var(--nm-muted,#d8d2ca)}
.nmx-change{font:12px ui-monospace,monospace;margin:2px 0;word-break:break-all}
.nmx-issue{font-size:12px;margin:2px 0}
.nmx-issue.error{color:var(--nm-danger,#ff9f7f)}
.nmx-issue.warning{color:var(--nm-warn,#ffd28f)}
.nmx-row{display:flex;gap:8px;flex-wrap:wrap;align-items:center;margin-top:8px}
.nmx-btn{background:var(--nm-bg-3,#314654);color:inherit;border:1px solid var(--nm-border,rgba(255,255,255,.14));border-radius:8px;padding:6px 12px;cursor:pointer;font:inherit}
.nmx-btn.primary{background:var(--nm-accent,#e35528);border-color:transparent;color:#fff}
.nmx-btn:disabled{opacity:.5;cursor:not-allowed}
.nmx-input{display:flex;gap:8px;padding:10px 14px;border-top:1px solid var(--nm-border,rgba(255,255,255,.14));background:var(--nm-bg-2,#263846)}
.nmx-input textarea{flex:1;resize:none;height:56px;background:var(--nm-bg-1,#1b2833);color:inherit;border:1px solid var(--nm-border,rgba(255,255,255,.14));border-radius:8px;padding:6px 8px;font:inherit}
.nmx-json{width:100%;min-height:140px;background:var(--nm-bg-1,#1b2833);color:inherit;border:1px solid var(--nm-border,rgba(255,255,255,.14));border-radius:8px;font:12px ui-monospace,monospace}
.nmx-progress{height:8px;border-radius:4px;background:var(--nm-bg-3,#314654);overflow:hidden}
.nmx-progress>div{height:100%;background:var(--nm-ok,#78d7aa);width:0}
.nmx-chart{width:100%;height:180px}
.nmx-chart text{fill:var(--nm-muted,#d8d2ca);font-size:10px}
`,
  });

  const launch = el("button", { class: "nmx-launch", type: "button", "aria-expanded": "false", text: "Experiment chat" });
  const log = el("div", { class: "nmx-body", role: "log", "aria-live": "polite" });
  const formCard = el("div", { class: "nmx-card" });
  const runCard = el("div", { class: "nmx-card" });
  const resultCard = el("div", { class: "nmx-card", hidden: "" });
  const input = el("textarea", { placeholder: "Describe the experiment, e.g. “Plot the F-I curve of a fast-spiking interneuron from rheobase to three times rheobase”", "aria-label": "Message" });
  const send = el("button", { class: "nmx-btn primary", type: "button", text: "Send" });
  const panel = el(
    "section",
    { class: "nmx-panel", role: "dialog", "aria-label": "Experiment chat" },
    el(
      "div",
      { class: "nmx-head" },
      el("h2", { text: "Experiment chat" }),
      el("button", { class: "nmx-btn", type: "button", text: "New chat", onclick: () => newChat() })
    ),
    log,
    el("div", { class: "nmx-input" }, input, send)
  );

  function scrollDown() {
    log.scrollTop = log.scrollHeight;
  }

  function addEntry(entry) {
    const role = entry.role || "notice";
    if (role === "tool") {
      const mark = entry.ok === false ? "✗" : "✓";
      log.insertBefore(el("div", { class: "nmx-tool", text: `${mark} ${entry.tool}: ${entry.text}` }), formCard);
    } else {
      log.insertBefore(el("div", { class: `nmx-msg nmx-${role}`, text: entry.text }), formCard);
    }
  }

  // ----- form, proposal, estimate ------------------------------------------

  function renderForm(form, estimate, estimateText) {
    state.form = form;
    state.estimate = estimate || null;
    formCard.replaceChildren(el("h3", { text: `Experiment form (version ${form ? form.version : 0})` }));
    if (!form) return;
    const pending = form.pending;
    if (pending) {
      formCard.append(el("div", { text: `Proposed change: ${pending.rationale || "(no reason given)"}` }));
      for (const change of pending.changes || []) {
        const before = change.before === undefined || change.before === null ? "∅" : JSON.stringify(change.before);
        const after = change.after === undefined || change.after === null ? "∅" : JSON.stringify(change.after);
        formCard.append(el("div", { class: "nmx-change", text: `${change.path || "/"}: ${before} → ${after}` }));
      }
      formCard.append(
        el(
          "div",
          { class: "nmx-row" },
          el("button", { class: "nmx-btn primary", type: "button", text: "Accept change", onclick: () => decide(pending.id, true) }),
          el("button", { class: "nmx-btn", type: "button", text: "Reject", onclick: () => decide(pending.id, false) })
        )
      );
    }
    const report = form.report || {};
    for (const issue of (report.issues || []).slice(0, 12)) {
      formCard.append(el("div", { class: `nmx-issue ${issue.severity}`, text: `${issue.path || "/"}: ${issue.message}` }));
    }
    const editor = el("textarea", { class: "nmx-json", "aria-label": "Experiment JSON", spellcheck: "false" });
    editor.value = JSON.stringify(form.value, null, 2);
    const details = el("details", {}, el("summary", { text: "Edit the experiment JSON" }), editor);
    details.append(
      el("div", { class: "nmx-row" }, el("button", { class: "nmx-btn", type: "button", text: "Save edits", onclick: () => saveForm(editor.value) }))
    );
    formCard.append(details);
    renderRun(estimateText);
  }

  function renderRun(estimateText) {
    runCard.replaceChildren(el("h3", { text: "Cost and run" }));
    const form = state.form;
    if (!form || !form.report || !form.report.valid) {
      runCard.append(el("div", { text: "The form is not valid yet; the estimate appears when it is." }));
      return;
    }
    if (form.pending) {
      runCard.append(el("div", { text: "Accept or reject the proposed change first." }));
      return;
    }
    if (!state.estimate) {
      runCard.append(el("div", { text: "No estimate is available for this form." }));
      return;
    }
    runCard.append(el("div", { text: `Estimate: ${estimateText || ""}` }));
    const physical = form.value && form.value.embodiment && form.value.embodiment.engine === "real_hexapod";
    if (physical) {
      runCard.append(
        el("div", {
          class: "nmx-issue warning",
          text: "This drives the real hexapod robot. Running needs your approval now, and the robot's own arm/disarm and emergency stop apply.",
        })
      );
    }
    const run = el("button", {
      class: "nmx-btn primary",
      type: "button",
      text: `Run (${state.estimate.runs} run${state.estimate.runs === 1 ? "" : "s"}, ${state.estimate.credits.toFixed(4)} credits)`,
      onclick: () => runExperiment(physical, run),
    });
    runCard.append(el("div", { class: "nmx-row" }, run));
  }

  async function decide(proposalId, accept) {
    try {
      await api("POST", `/api/agentic/chat/${state.session}/${accept ? "accept" : "reject"}`, { proposal_id: proposalId });
    } catch (error) {
      addEntry({ role: "notice", text: error.message });
    }
    await refresh();
  }

  async function saveForm(text) {
    let value;
    try {
      value = JSON.parse(text);
    } catch (error) {
      addEntry({ role: "notice", text: `The JSON does not parse: ${error.message}` });
      return;
    }
    try {
      await api("PUT", `/api/agentic/chat/${state.session}/form`, { value });
    } catch (error) {
      addEntry({ role: "notice", text: error.message });
    }
    await refresh();
  }

  async function runExperiment(physical, button) {
    const digest = state.estimate && state.estimate.digest;
    if (!digest) return;
    const body = { confirm_estimate_digest: digest, idempotency_key: `${state.session}-${digest.slice(7, 23)}` };
    if (physical) {
      if (!window.confirm("Run this experiment on the real hexapod robot? Make sure the robot is clear and you can reach its emergency stop.")) return;
      try {
        const approval = await api("POST", "/api/agentic/approvals", {
          tool: "experiment_submit",
          args: { spec: state.form.value, confirm_estimate_digest: digest },
          session: state.session,
        });
        body.approval_token = approval.approval_token;
      } catch (error) {
        addEntry({ role: "notice", text: `Approval failed: ${error.message}` });
        return;
      }
    }
    button.disabled = true;
    try {
      const receipt = await api("POST", `/api/agentic/chat/${state.session}/run`, body);
      const id = receipt.value && receipt.value.experiment_id;
      addEntry({ role: "notice", text: receipt.text || `Submitted ${id}.` });
      if (id) follow(id);
    } catch (error) {
      addEntry({ role: "notice", text: error.message });
      button.disabled = false;
      await refresh();
    }
    scrollDown();
  }

  // ----- progress and results ---------------------------------------------

  function follow(id) {
    if (state.events) state.events.close();
    resultCard.hidden = false;
    const bar = el("div");
    const label = el("div", { text: `Experiment ${id}: queued` });
    const cancel = el("button", {
      class: "nmx-btn",
      type: "button",
      text: "Cancel",
      onclick: async () => {
        try {
          await api("POST", `/api/experiments/${encodeURIComponent(id)}/cancel`);
        } catch (error) {
          addEntry({ role: "notice", text: error.message });
        }
      },
    });
    resultCard.replaceChildren(el("h3", { text: "Progress" }), label, el("div", { class: "nmx-progress" }, bar), el("div", { class: "nmx-row" }, cancel));
    const source = new EventSource(`/api/experiments/${encodeURIComponent(id)}/events`);
    state.events = source;
    source.addEventListener("status", (event) => {
      const status = JSON.parse(event.data);
      bar.style.width = `${Math.round(100 * (status.fraction_done || 0))}%`;
      label.textContent = `Experiment ${id}: ${status.state}, ${status.runs_done}/${status.runs_total} runs`;
      if (["completed", "failed", "cancelled"].includes(status.state)) {
        source.close();
        cancel.disabled = true;
        showResults(id);
      }
    });
    source.onerror = () => {
      source.close();
      showResults(id);
    };
  }

  function chart(points, xLabel, yLabel) {
    const ns = "http://www.w3.org/2000/svg";
    const svg = document.createElementNS(ns, "svg");
    svg.setAttribute("class", "nmx-chart");
    svg.setAttribute("viewBox", "0 0 320 180");
    svg.setAttribute("role", "img");
    svg.setAttribute("aria-label", `${yLabel} against ${xLabel}`);
    const xs = points.map((p) => Number(p.x));
    const ys = points.map((p) => Number(p.y));
    if (!xs.every(Number.isFinite) || xs.length === 0) return null;
    const [x0, x1] = [Math.min(...xs), Math.max(...xs)];
    const [y0, y1] = [Math.min(0, ...ys), Math.max(...ys)];
    const sx = (x) => 40 + (270 * (x - x0)) / (x1 - x0 || 1);
    const sy = (y) => 150 - (130 * (y - y0)) / (y1 - y0 || 1);
    const add = (tag, attrs) => {
      const node = document.createElementNS(ns, tag);
      for (const [k, v] of Object.entries(attrs)) node.setAttribute(k, v);
      svg.append(node);
      return node;
    };
    add("line", { x1: 40, y1: 150, x2: 310, y2: 150, stroke: "currentColor", "stroke-opacity": 0.4 });
    add("line", { x1: 40, y1: 20, x2: 40, y2: 150, stroke: "currentColor", "stroke-opacity": 0.4 });
    const order = points.map((_, i) => i).sort((a, b) => xs[a] - xs[b]);
    add("polyline", {
      points: order.map((i) => `${sx(xs[i])},${sy(ys[i])}`).join(" "),
      fill: "none",
      stroke: "#f07a52",
      "stroke-width": 2,
    });
    for (const i of order) add("circle", { cx: sx(xs[i]), cy: sy(ys[i]), r: 3, fill: "#f07a52" });
    add("text", { x: 175, y: 172, "text-anchor": "middle" }).textContent = xLabel;
    add("text", { x: 4, y: 14 }).textContent = yLabel;
    add("text", { x: 40, y: 162, "text-anchor": "middle" }).textContent = x0.toPrecision(3);
    add("text", { x: 310, y: 162, "text-anchor": "middle" }).textContent = x1.toPrecision(3);
    add("text", { x: 36, y: 24, "text-anchor": "end" }).textContent = y1.toPrecision(3);
    return svg;
  }

  async function showResults(id) {
    try {
      const outcome = await api("GET", `/api/experiments/${encodeURIComponent(id)}/results`);
      const results = outcome.value || {};
      resultCard.hidden = false;
      resultCard.replaceChildren(el("h3", { text: `Results: ${results.status ? results.status.title : id}` }));
      resultCard.append(el("div", { text: results.summary || outcome.text || "No summary." }));
      for (const [name, analysis] of Object.entries(results.analyses || {})) {
        if (analysis.type === "scan_curve" && Array.isArray(analysis.points)) {
          const svg = chart(analysis.points, analysis.axis || "value", `${name} (${analysis.measure})`);
          if (svg) resultCard.append(svg);
        }
      }
      const raw = el("textarea", { class: "nmx-json", readonly: "", "aria-label": "Analyses" });
      raw.value = JSON.stringify(results.analyses || {}, null, 2);
      resultCard.append(el("details", {}, el("summary", { text: "Analyses (JSON)" }), raw));
    } catch (error) {
      addEntry({ role: "notice", text: error.message });
    }
    scrollDown();
  }

  // ----- chat -------------------------------------------------------------

  async function refresh() {
    try {
      const data = await api("GET", `/api/agentic/chat/${state.session}`);
      renderForm(data.form, data.estimate, data.estimate_text);
    } catch (error) {
      addEntry({ role: "notice", text: error.message });
    }
  }

  async function sendMessage() {
    const text = input.value.trim();
    if (!text || state.busy) return;
    if (!state.enabled) {
      addEntry({ role: "notice", text: "The assistant is not configured on this server. You can still edit the experiment JSON below." });
      return;
    }
    state.busy = true;
    send.disabled = true;
    input.value = "";
    addEntry({ role: "user", text });
    const thinking = el("div", { class: "nmx-tool", text: "The assistant is working…" });
    log.insertBefore(thinking, formCard);
    scrollDown();
    try {
      const turn = await api("POST", `/api/agentic/chat/${state.session}`, { message: text });
      thinking.remove();
      for (const entry of (turn.entries || []).slice(1)) addEntry(entry);
      renderForm(turn.form, turn.estimate, turn.estimate_text);
    } catch (error) {
      thinking.remove();
      addEntry({ role: "notice", text: error.message });
    } finally {
      state.busy = false;
      send.disabled = false;
      scrollDown();
    }
  }

  async function newChat() {
    try {
      await api("DELETE", `/api/agentic/chat/${state.session}`);
    } catch (error) {
      if (error.status === 409) {
        addEntry({ role: "notice", text: "The assistant is still answering; start a new chat when it has finished." });
        return;
      }
      /* otherwise the old session ages out */
    }
    sessionStorage.removeItem(SESSION_KEY);
    state.session = sessionId();
    for (const node of Array.from(log.children)) {
      if (node !== formCard && node !== runCard && node !== resultCard) node.remove();
    }
    resultCard.hidden = true;
    await refresh();
  }

  async function openPanel() {
    state.open = !state.open;
    panel.classList.toggle("nmx-open", state.open);
    launch.setAttribute("aria-expanded", String(state.open));
    if (!state.open) return;
    if (!state.session) {
      state.session = sessionId();
      try {
        const config = await api("GET", "/api/agentic/chat");
        state.enabled = Boolean(config.enabled);
      } catch (_) {
        state.enabled = false;
      }
      addEntry({
        role: "assistant",
        text: state.enabled
          ? "Tell me the experiment you want in plain English. I will put it on the form for you to check; nothing runs until you press Run."
          : "The assistant is not configured on this server. You can still write or edit the experiment JSON below and run it.",
      });
      try {
        const data = await api("GET", `/api/agentic/chat/${state.session}`);
        for (const entry of data.entries || []) addEntry(entry);
        renderForm(data.form, data.estimate, data.estimate_text);
      } catch (error) {
        addEntry({ role: "notice", text: error.message });
      }
    }
    input.focus();
  }

  function mount() {
    document.head.append(style);
    log.append(formCard, runCard, resultCard);
    document.body.append(launch, panel);
    launch.addEventListener("click", openPanel);
    send.addEventListener("click", sendMessage);
    input.addEventListener("keydown", (event) => {
      if (event.key === "Enter" && !event.shiftKey) {
        event.preventDefault();
        sendMessage();
      }
    });
    const linked = new URLSearchParams(window.location.search).get("experiment");
    if (linked && /^[A-Za-z0-9_-]{1,64}$/.test(linked)) {
      openPanel().then(() => follow(linked));
    }
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", mount);
  else mount();
})();
