// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// AMES web UI: vanilla JavaScript, no dependencies. All data is rendered
// with textContent (never innerHTML); the PCB SVG is generated and escaped
// by the server and parsed with DOMParser.
"use strict";

(function () {
  const BASE = (document.querySelector('meta[name="ames-base"]') || {}).content || "";
  const API = BASE + "/api/ames/v1";
  const TRACE_COLOURS = ["#f2d43a", "#3fd6ff", "#ff5bd1", "#7cff6b"];
  const view = document.getElementById("view");
  let token = "";
  try { token = sessionStorage.getItem("ames-token") || ""; } catch (_) { token = ""; }
  let route = { view: "circuits" };
  let renderSeq = 0;
  const live = { circuit: null, onJob: null, refresh: null };

  // ---------------------------------------------------------------- helpers
  function h(tag, attrs, ...children) {
    const el = document.createElement(tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      if (v === null || v === undefined || v === false) continue;
      if (k === "class") el.className = v;
      else if (k === "text") el.textContent = v;
      else if (k.startsWith("on") && typeof v === "function") el.addEventListener(k.slice(2), v);
      else el.setAttribute(k, v === true ? "" : String(v));
    }
    for (const c of children.flat()) {
      if (c === null || c === undefined || c === false) continue;
      el.append(c instanceof Node ? c : document.createTextNode(String(c)));
    }
    return el;
  }
  // replaceChildren without the null/false placeholders used for optional parts.
  function fill(el, ...kids) {
    el.replaceChildren(...kids.flat().filter((k) => k !== null && k !== undefined && k !== false));
  }
  function fmt(v, digits) {
    if (v === null || v === undefined || v === "" || (typeof v === "number" && !isFinite(v))) return "–";
    if (typeof v !== "number") return String(v);
    return v.toFixed(digits === undefined ? 3 : digits);
  }
  function signed(v, digits) {
    if (typeof v !== "number" || !isFinite(v)) return "–";
    return (v >= 0 ? "+" : "") + v.toFixed(digits === undefined ? 3 : digits);
  }
  function when(unix) {
    if (typeof unix !== "number") return "–";
    const d = new Date(unix * 1000);
    return d.toISOString().replace("T", " ").replace(/\.\d+Z$/, " UTC");
  }
  function ago(s) {
    if (typeof s !== "number") return "–";
    if (s < 90) return Math.round(s) + " s ago";
    if (s < 5400) return Math.round(s / 60) + " min ago";
    if (s < 172800) return Math.round(s / 3600) + " h ago";
    return Math.round(s / 86400) + " d ago";
  }
  function substrateBadge(sub, big) {
    const hw = sub === "fpaa_hardware";
    return h("span", {
      class: "badge " + (hw ? "hw" : "sim") + (big ? " big" : ""),
      title: hw ? "Configured on a physical FPAA and measured there" : "From the simulated board: a model, never evidence about hardware",
    }, hw ? "FPAA hardware" : "Simulated board");
  }
  function card(label, value, sub) {
    return h("div", { class: "card" }, h("div", { class: "label" }, label), h("div", { class: "metric" }, value), sub ? h("div", { class: "sub muted" }, sub) : null);
  }
  function kv(pairs) {
    const dl = h("dl", { class: "kv" });
    for (const [k, v] of pairs) {
      dl.append(h("dt", {}, k), h("dd", {}, v instanceof Node ? v : fmtAny(v)));
    }
    return dl;
  }
  function fmtAny(v) {
    if (v === null || v === undefined) return "–";
    if (typeof v === "number") return Number.isInteger(v) ? String(v) : v.toPrecision(6);
    if (typeof v === "object") return JSON.stringify(v);
    return String(v);
  }
  function table(columns, rows, caption) {
    const thead = h("thead", {}, h("tr", {}, columns.map((c) => h("th", { scope: "col", class: c.num ? "num" : null }, c.label))));
    const tbody = h("tbody");
    for (const r of rows) {
      tbody.append(h("tr", {}, columns.map((c) => {
        const v = c.render ? c.render(r) : r[c.key];
        return h("td", { class: c.num ? "num" : null }, v instanceof Node ? v : (c.num ? fmt(v, c.digits) : fmtAny(v)));
      })));
    }
    return h("div", { class: "table-wrap" }, h("table", {}, caption ? h("caption", { class: "hidden" }, caption) : null, thead, tbody));
  }
  function notice(text, kind) {
    return h("div", { class: "notice " + (kind || ""), role: kind === "bad" ? "alert" : null }, text);
  }
  function pendingNote(text) {
    return h("p", { class: "muted", role: "status" }, h("span", { class: "spinner", "aria-hidden": "true" }), text);
  }
  function setStatus(id, text, cls) {
    const el = document.getElementById(id);
    if (!el) return;
    el.textContent = text;
    el.className = "status " + (cls || "");
  }

  class HttpError extends Error {
    constructor(status, body) {
      super((body && (body.message || body.error)) || ("HTTP " + status));
      this.status = status;
      this.body = body;
    }
  }

  async function api(path, opts) {
    const headers = Object.assign({ Accept: "application/json" }, (opts && opts.headers) || {});
    if (token) headers.Authorization = "Bearer " + token;
    const init = { credentials: "same-origin", headers };
    if (opts && opts.method) {
      init.method = opts.method;
      if (opts.json !== undefined) {
        headers["Content-Type"] = "application/json";
        init.body = JSON.stringify(opts.json);
      }
    }
    const res = await fetch(API + path, init);
    if (res.status === 202) return { pending: true, body: await res.json().catch(() => ({})) };
    const type = res.headers.get("content-type") || "";
    const body = type.includes("json") ? await res.json().catch(() => null) : await res.text();
    if (!res.ok) {
      if (res.status === 401 || res.status === 403) noteAuth(res.status, body);
      throw new HttpError(res.status, typeof body === "object" ? body : { message: String(body).slice(0, 200) });
    }
    return { pending: false, body };
  }

  function noteAuth(status, body) {
    if (status === 401) setStatus("auth-status", "Sign-in required", "bad");
    else setStatus("auth-status", "No ames access for this account", "bad");
    if (body && body.login_url && !document.getElementById("login-link")) {
      const el = document.getElementById("auth-status");
      el.after(h("a", { id: "login-link", class: "site-nav-link", href: body.login_url }, "Sign in"));
    }
  }

  function errorBlock(e) {
    const msg = e instanceof HttpError ? e.status + ": " + e.message : String(e && e.message ? e.message : e);
    return notice("Could not load: " + msg, "bad");
  }

  // Poll an endpoint that may answer 202 until it is ready (or the view
  // changes). Job events over SSE wake it early.
  function pollJob(path, seq, onPending, onReady, onError) {
    let delay = 800;
    let timer = null;
    const attempt = async () => {
      if (seq !== renderSeq) return;
      try {
        const r = await api(path);
        if (seq !== renderSeq) return;
        if (r.pending) {
          onPending(r.body);
          timer = setTimeout(attempt, delay);
          delay = Math.min(delay * 1.5, 4000);
        } else {
          live.onJob = null;
          onReady(r.body);
        }
      } catch (e) {
        if (seq === renderSeq) onError(e);
      }
    };
    live.onJob = () => { if (timer) { clearTimeout(timer); timer = null; attempt(); } };
    attempt();
  }

  // ---------------------------------------------------------------- routing
  function parseHash() {
    const parts = (location.hash || "#/circuits").replace(/^#\/?/, "").split("/").map(decodeURIComponent);
    const v = parts[0] || "circuits";
    if (v === "circuits" && parts[1]) return { view: "circuit", id: parts[1], tab: parts[2] || "overview" };
    if (v === "experiments" && parts[1]) return { view: "experiment", name: parts[1] };
    if (["circuits", "experiments", "fleet", "capacity", "discovery", "storage"].includes(v)) return { view: v };
    return { view: "circuits" };
  }

  const VIEWS = {
    circuits: renderCircuits, circuit: renderCircuit, experiments: renderExperiments,
    experiment: renderExperiment, fleet: renderFleet, capacity: renderCapacity,
    discovery: renderDiscovery, storage: renderStorage,
  };

  // Navigation: a new view. The old content keeps its height while the new
  // one loads, so the page does not collapse and jump.
  function render() {
    route = parseHash();
    renderSeq += 1;
    live.circuit = null;
    live.onJob = null;
    live.refresh = null;
    refreshState.lastHtml = null;
    const top = route.view === "circuit" ? "circuits" : route.view === "experiment" ? "experiments" : route.view;
    for (const a of document.querySelectorAll(".main-tabs a")) {
      if (a.dataset.view === top) a.setAttribute("aria-current", "page");
      else a.removeAttribute("aria-current");
    }
    holdHeight(view);
    fill(view, pendingNote("Loading…"));
    view.setAttribute("aria-busy", "true");
    const seq = renderSeq;
    Promise.resolve(VIEWS[route.view](seq, view)).then(() => {
      if (seq === renderSeq && live.refresh) {
        refreshState.lastHtml = view.innerHTML;
        markUpdated();
      }
    }).catch((e) => {
      if (seq === renderSeq) fill(view, errorBlock(e));
    }).finally(() => {
      if (seq === renderSeq) {
        view.setAttribute("aria-busy", "false");
        releaseHeight(view);
      }
    });
  }

  // ------------------------------------------------- stable live refresh
  // A background update builds the view off-screen and swaps it in only when
  // it differs, keeping the reader's place: page and table scroll, open
  // <details>, focus and caret. It waits while the reader is typing,
  // choosing, dragging or selecting text, and runs at most every few seconds
  // per view (a fleet sends an event for every heartbeat and demand report).
  const MIN_REFRESH_MS = { circuits: 5000, experiments: 3000, fleet: 10000, capacity: 10000, discovery: 10000, storage: 10000 };
  const IDLE_BEFORE_REFRESH_MS = 6000;
  const refreshState = { inFlight: false, again: false, last: 0, timer: null, dirty: false, lastHtml: null, activity: 0, pointerDown: false, feed: "" };

  function holdHeight(el) { el.style.minHeight = el.offsetHeight + "px"; }
  function releaseHeight(el) { requestAnimationFrame(() => { el.style.minHeight = ""; }); }

  function userIsInteracting() {
    if (refreshState.pointerDown) return true;
    const sel = window.getSelection ? window.getSelection() : null;
    if (sel && !sel.isCollapsed && sel.anchorNode && view.contains(sel.anchorNode)) return true;
    const a = document.activeElement;
    const editing = a && view.contains(a) && a.matches("input, select, textarea");
    return Boolean(editing && Date.now() - refreshState.activity < IDLE_BEFORE_REFRESH_MS);
  }

  // Elements matched between the old and the new view by a stable key (the
  // summary, caption or label text, then the order among equals).
  function keyed(root, selector, keyOf) {
    const seen = new Map();
    return Array.from(root.querySelectorAll(selector)).map((el) => {
      const k = keyOf(el);
      const n = (seen.get(k) || 0) + 1;
      seen.set(k, n);
      return [k + "#" + n, el];
    });
  }
  const detailsKey = (d) => { const s = d.querySelector("summary"); return s ? s.textContent.trim() : ""; };
  const scrollerKey = (el) => {
    const cap = el.querySelector("caption");
    return el.getAttribute("aria-label") || (cap ? cap.textContent.trim() : "") || el.className;
  };
  const SCROLLERS = ".table-wrap, pre.code";

  function snapshotUi(root) {
    const a = document.activeElement;
    let focus = null;
    if (a && a.id && root.contains(a)) {
      focus = { id: a.id };
      try { focus.start = a.selectionStart; focus.end = a.selectionEnd; } catch (_) { /* not a text field */ }
    }
    return {
      x: window.scrollX,
      y: window.scrollY,
      details: new Map(keyed(root, "details", detailsKey).map(([k, d]) => [k, d.open])),
      scrollers: new Map(keyed(root, SCROLLERS, scrollerKey).map(([k, el]) => [k, [el.scrollTop, el.scrollLeft]])),
      focus,
    };
  }

  function restoreUi(root, ui) {
    for (const [k, d] of keyed(root, "details", detailsKey)) if (ui.details.has(k)) d.open = ui.details.get(k);
    for (const [k, el] of keyed(root, SCROLLERS, scrollerKey)) {
      const pos = ui.scrollers.get(k);
      if (pos) { el.scrollTop = pos[0]; el.scrollLeft = pos[1]; }
    }
    if (ui.focus) {
      const el = document.getElementById(ui.focus.id);
      if (el && root.contains(el)) {
        el.focus({ preventScroll: true });
        if (typeof ui.focus.start === "number") { try { el.setSelectionRange(ui.focus.start, ui.focus.end); } catch (_) { /* not a text field */ } }
      }
    }
    window.scrollTo(ui.x, ui.y);
  }

  async function refresh(manual) {
    if (!live.refresh || !VIEWS[route.view]) return;
    if (refreshState.inFlight) { refreshState.again = true; return; }
    if (!manual && userIsInteracting()) { scheduleRefresh(2000); return; }
    refreshState.inFlight = true;
    const seq = renderSeq;
    const staging = document.createElement("div");
    try {
      await VIEWS[route.view](seq, staging);
      if (seq !== renderSeq) return;
      if (!manual && userIsInteracting()) { refreshState.again = true; return; }
      const html = staging.innerHTML;
      if (html !== refreshState.lastHtml) {
        const ui = snapshotUi(view);
        holdHeight(view);
        view.replaceChildren(...staging.childNodes);
        restoreUi(view, ui);
        releaseHeight(view);
        refreshState.lastHtml = html;
      }
      markUpdated();
    } catch (e) {
      if (seq === renderSeq) {
        const msg = e instanceof HttpError ? e.status + ": " + e.message : String(e && e.message ? e.message : e);
        setStatus("live-status", "Update failed (" + msg + "), showing the last data", "warn");
      }
    } finally {
      refreshState.inFlight = false;
      refreshState.last = Date.now();
      if (refreshState.again) { refreshState.again = false; scheduleRefresh(2000); }
    }
  }

  function scheduleRefresh(delay) {
    if (!live.refresh) return;
    if (document.hidden) { refreshState.dirty = true; return; }
    if (refreshState.timer) return;
    const gap = MIN_REFRESH_MS[route.view] || 5000;
    const wait = Math.max(delay === undefined ? 1500 : delay, refreshState.last + gap - Date.now());
    refreshState.timer = setTimeout(() => { refreshState.timer = null; refresh(false); }, wait);
  }

  function markUpdated() {
    const t = new Date().toISOString().slice(11, 19);
    setStatus("live-status", (refreshState.feed || "Live") + " · updated " + t + " UTC", refreshState.feed.startsWith("Polling") ? "warn" : "ok");
  }

  for (const type of ["keydown", "input", "change", "pointerdown", "wheel"]) {
    view.addEventListener(type, () => { refreshState.activity = Date.now(); }, { passive: true });
  }
  view.addEventListener("pointerdown", () => { refreshState.pointerDown = true; });
  window.addEventListener("pointerup", () => { refreshState.pointerDown = false; });
  window.addEventListener("pointercancel", () => { refreshState.pointerDown = false; });
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden && refreshState.dirty) { refreshState.dirty = false; scheduleRefresh(0); }
  });

  // ---------------------------------------------------------------- circuits
  // Every circuit permutation AMES holds (provenance records and kernel
  // designs), ordered by usefulness (PROPOSED) interleaved across kernels and
  // circuit types. This is the AMES-internal view, so it lists everything
  // (include=all); consumers only ever get working circuits.
  const listState = { sort: "usefulness", kernel: "", type: "", kind: "", working: "", substrate: "", search: "" };

  function usefulnessCell(u) {
    const a = u.axes;
    return h("span", {
      class: "mono",
      title: "PROPOSED usefulness: possible " + fmt(a.possible, 2) + ", effective " + fmt(a.effective, 2) + ", practical " + fmt(a.practical, 2) + ", efficient " + fmt(a.efficient, 2) + ", lowest cost " + fmt(a.cost, 2),
    }, fmt(u.score, 3));
  }
  function workingBadges(w, why) {
    if (!w || !w.length) return h("span", { class: "badge fail", title: (why || []).join("; ") || "not working for any use" }, "not working");
    return h("span", {}, w.map((u) => h("span", { class: "badge pass", title: "working for " + u + " use" }, u.replace("_", " "))));
  }

  async function renderCircuits(seq, target) {
    const q = new URLSearchParams({ include: "all" });
    if (listState.sort !== "usefulness") q.set("sort", listState.sort);
    if (listState.kernel) q.set("kernel", listState.kernel);
    if (listState.type) q.set("type", listState.type);
    if (listState.kind) q.set("kind", listState.kind);
    // Totals and the filter options come from the unfiltered table.
    const filtered = listState.kernel || listState.type || listState.kind;
    const [r, all] = await Promise.all([api("/usefulness?" + q), filtered ? api("/usefulness?include=all&limit=1") : null]);
    if (seq !== renderSeq) return;
    setStatus("auth-status", "Access ok", "ok");
    const t = r.body, every = all ? all.body : t;
    const rows0 = t.rows;
    const select = (id, opts, value, on) => {
      const el = h("select", { id, onchange: (e) => on(e.target.value) }, opts.map(([v, l]) => h("option", { value: v }, l)));
      el.value = value;
      return el;
    };
    const sortSel = select("f-sort", [["usefulness", "Usefulness, across kernels and types"], ["global", "Usefulness, one list"], ["newest", "Newest first"]], listState.sort, (v) => { listState.sort = v; refresh(true); });
    const kernelSel = select("f-kernel", [["", "All kernels"]].concat(every.kernels.map((k) => [k.name, k.name + " (" + k.working + "/" + k.circuits + " working)"])), listState.kernel, (v) => { listState.kernel = v; refresh(true); });
    const typeSel = select("f-type", [["", "All circuit types"]].concat(every.types.map((k) => [k.name, k.name + " (" + k.circuits + ")"])), listState.type, (v) => { listState.type = v; refresh(true); });
    const kindSel = select("f-kind", [["", "Records and designs"], ["record", "Provenance records"], ["design", "Kernel designs (simulated)"]], listState.kind, (v) => { listState.kind = v; refresh(true); });
    const workSel = select("f-working", [["", "Working or not"], ["working", "Working only"], ["not", "Not working only"]], listState.working, (v) => { listState.working = v; drawRows(); });
    const subSel = select("f-sub", [["", "All substrates"], ["fpaa_hardware", "FPAA hardware"], ["fpaa_simulated", "Simulated board"], ["simulated", "Simulated design"]], listState.substrate, (v) => { listState.substrate = v; drawRows(); });
    const search = h("input", { id: "f-search", type: "search", value: listState.search, placeholder: "title, id, kernel or type" });
    search.addEventListener("input", (e) => { listState.search = e.target.value; drawRows(); });
    const tableHost = h("div");
    function drawRows() {
      const needle = listState.search.toLowerCase();
      const rows = rows0.filter((c) => (!needle || (c.title + " " + c.id + " " + c.kernel + " " + c.circuit_type).toLowerCase().includes(needle))
        && (!listState.substrate || c.substrate === listState.substrate)
        && (listState.working === "" || (listState.working === "working") === (c.working_for.length > 0)));
      fill(tableHost, rows.length ? table([
        { label: "#", key: "rank", num: true, digits: 0 },
        { label: "Circuit", render: (c) => h("div", {},
          c.kind === "record" ? h("a", { class: "row-link", href: "#/circuits/" + encodeURIComponent(c.id) }, c.title) : h("a", { class: "row-link", href: "#/discovery" }, c.title),
          h("div", { class: "muted small mono" }, c.id)) },
        { label: "Kind", render: (c) => h("span", { class: "badge kind" }, c.kind) },
        { label: "Kernel", render: (c) => h("span", {}, c.kernel, h("span", { class: "muted small" }, " #" + c.kernel_rank)) },
        { label: "Type", key: "circuit_type" },
        { label: "Substrate", render: (c) => c.substrate === "simulated" ? h("span", { class: "badge sim", title: "SIMULATED harness result" }, "Simulated design") : substrateBadge(c.substrate) },
        { label: "Usefulness (PROPOSED)", render: (c) => usefulnessCell(c.usefulness), num: true },
        { label: "Working for", render: (c) => workingBadges(c.working_for, c.detail && c.detail.not_working_because) },
        { label: "Stored", render: (c) => c.pruned ? h("span", { class: "badge stale", title: "run files pruned under storage pressure; the digest stays" }, "pruned") : c.promoted ? h("span", { class: "badge pass" }, "promoted") : "–" },
        { label: "Logged", render: (c) => c.logged_unix_s ? when(c.logged_unix_s) : "–" },
      ], rows, "Circuits") : h("p", { class: "muted" }, "No circuits match. Records appear as orchestrators log them; kernel designs as discovery results arrive."));
    }
    drawRows();
    fill(target,
      h("div", { class: "section-head" }, h("h2", { class: "section-title" }, "Circuits"),
        h("button", { class: "secondary", type: "button", onclick: () => refresh(true) }, "Refresh")),
      h("div", { class: "cards" },
        card("Circuits held", String(every.total), every.kernels.length + " kernels, " + every.types.length + " circuit types"),
        card("Working", String(every.working), "only these leave AMES"),
        card("Shown", String(t.matching), t.order === "usefulness_interleaved" ? "best of every kernel and type first" : t.order === "usefulness_global" ? "one usefulness list" : "newest first")),
      notice("Usefulness is PROPOSED: a weighted mean of possible, effective, practical, efficient and lowest cost (weights " +
        Object.entries(t.weights).map(([k, v]) => k + " " + v).join(", ") + "). It orders this table and decides which circuits storage pruning drops first; it never changes a verdict. Consumers (nodes, orchestrators, PCB and BOM downloads) only ever get working circuits.", "info"),
      h("div", { class: "filters" },
        h("label", { for: "f-sort" }, "Order", sortSel),
        h("label", { for: "f-kernel" }, "Kernel", kernelSel),
        h("label", { for: "f-type" }, "Type", typeSel),
        h("label", { for: "f-kind" }, "Kind", kindSel),
        h("label", { for: "f-working" }, "Working", workSel),
        h("label", { for: "f-sub" }, "Substrate", subSel),
        h("label", { for: "f-search" }, "Search", search)),
      tableHost);
    live.refresh = true;
  }

  const TABS = [
    ["overview", "Overview"],
    ["spice", "SPICE"],
    ["scope", "Oscilloscope"],
    ["pcb", "PCB"],
    ["compare", "FPAA vs software"],
  ];

  async function renderCircuit(seq) {
    const id = route.id;
    const enc = encodeURIComponent(id);
    // The record itself (internal view), and what a consumer would get for
    // each use: the same gate every consumer path applies.
    const gate = (use) => api("/circuits/" + enc + "?use=" + use).then(() => ({ use, ok: true })).catch((e) => ({ use, ok: false, why: e.body && e.body.reasons ? e.body.reasons : [e.message] }));
    const [r, ...gates] = await Promise.all([api("/circuits/" + enc + "?include=all"), gate("functional"), gate("hardware"), gate("biological")]);
    if (seq !== renderSeq) return;
    setStatus("auth-status", "Access ok", "ok");
    const rec = r.body;
    live.circuit = id;
    const tab = TABS.some(([k]) => k === route.tab) ? route.tab : "overview";
    const tablist = h("div", { class: "tabs-bar", role: "tablist", "aria-label": "Circuit views" });
    const panel = h("div", { role: "tabpanel", id: "tab-panel", tabindex: "0", "aria-labelledby": "tab-" + tab });
    TABS.forEach(([key, label]) => {
      const b = h("button", {
        type: "button", role: "tab", id: "tab-" + key, "aria-selected": key === tab ? "true" : "false",
        "aria-controls": "tab-panel", tabindex: key === tab ? "0" : "-1",
        onclick: () => { location.hash = "#/circuits/" + encodeURIComponent(id) + "/" + key; },
      }, label);
      b.addEventListener("keydown", (e) => {
        const i = TABS.findIndex(([k]) => k === key);
        let j = null;
        if (e.key === "ArrowRight") j = (i + 1) % TABS.length;
        if (e.key === "ArrowLeft") j = (i + TABS.length - 1) % TABS.length;
        if (e.key === "Home") j = 0;
        if (e.key === "End") j = TABS.length - 1;
        if (j !== null) {
          e.preventDefault();
          location.hash = "#/circuits/" + encodeURIComponent(id) + "/" + TABS[j][0];
          setTimeout(() => { const t = document.getElementById("tab-" + TABS[j][0]); if (t) t.focus(); }, 30);
        }
      });
      tablist.append(b);
    });
    const hw = rec.substrate === "fpaa_hardware";
    fill(view, 
      h("div", { class: "detail-head" },
        h("a", { href: "#/circuits", class: "button secondary", "aria-label": "Back to the circuit list" }, "← Circuits"),
        h("h2", {}, rec.title),
        substrateBadge(rec.substrate, true)),
      h("div", { class: "muted small mono" }, id + " · logged " + when(rec.logged_unix_s) + " · " + rec.board),
      hw ? null : notice("Simulated board: this record is a model of the FPAA, never evidence about hardware.", ""),
      h("div", { class: "gate-row small" }, h("span", { class: "muted" }, "Consumer gate: "),
        gates.map((g) => h("span", { class: "badge " + (g.ok ? "pass" : "fail"), title: g.ok ? "consumers may use it for " + g.use + " use" : g.why.join("; ") }, g.use + (g.ok ? " ok" : " refused")))),
      gates[0].ok ? null : notice("Not working: consumers never receive this circuit (" + gates[0].why.join("; ") + "). Shown here because this is the AMES-internal view.", "warn"),
      tablist, panel);
    const fns = { overview: tabOverview, spice: tabSpice, scope: tabScope, pcb: tabPcb, compare: tabCompare };
    await fns[tab](rec, panel, seq, id);
  }

  function tabOverview(rec, panel) {
    const b = rec.behaviour, a = rec.aarnn, ev = rec.evidence, f = rec.fpaa;
    const blocks = h("table", {}, h("thead", {}, h("tr", {}, ["Bank", "Byte", "Data", "Meaning"].map((x) => h("th", { scope: "col" }, x)))),
      h("tbody", {}, f.blocks.map((bl) => h("tr", {}, h("td", {}, String(bl.bank)), h("td", {}, String(bl.byte)),
        h("td", { class: "mono" }, bl.data.map((x) => x.toString(16).padStart(2, "0")).join(" ")), h("td", {}, bl.meaning)))));
    const sc = rec.spice_check;
    fill(panel, 
      h("div", { class: "cards" },
        card("Measured", fmt(b.measured_hz, 4) + " Hz", "± " + fmt(b.uncertainty_hz, 4) + " Hz (1 sd)"),
        card("Requested", fmt(b.requested_hz, 4) + " Hz", "error " + signed(b.error_vs_requested_pct, 3) + " % (tolerance " + fmt(b.tolerance_pct, 1) + " %)"),
        card("Reward", fmt(ev.reward, 3), "previous best " + fmt(ev.previous_best, 3) + " · baseline " + fmt(ev.baseline_reward, 3)),
        card("FPAA slot", "chip " + f.chip + " · CAB " + f.cab, "f_CAB " + fmt(f.f_cab_hz, 3) + " Hz")),
      h("div", { class: "detail-grid" },
        h("div", { class: "block wide" }, h("h3", {}, "Description"), h("p", {}, rec.description)),
        h("div", { class: "block" }, h("h3", {}, "AARNN kernel portion"), h("p", {}, a.portion),
          kv([["Layer", a.layer], ["Kernel", a.kernel], ["Demand", a.demand], ["Context", a.context], ["Amplitude", a.amplitude], ["Phase (rad)", a.phase_rad], ["log2 ratio", a.log2_ratio]])),
        h("div", { class: "block" }, h("h3", {}, "Runner interface"), h("p", { class: "mono small" }, a.runner_interface),
          h("h3", {}, "Evidence"),
          kv([["Event", ev.event], ["Tick", ev.tick], ["Health", ev.fitness.health], ["Primary", ev.fitness.primary], ["Cost", ev.fitness.cost], ["Reward", ev.reward], ["Previous best", ev.previous_best], ["Baseline reward", ev.baseline_reward], ["Margin", ev.margin]])),
        h("div", { class: "block" }, h("h3", {}, "FPAA reproduction"),
          kv([["Device", f.device], ["Primary design", f.primary], ["Capacitor codes", f.caps.join(", ")], ["System prescaler code", f.sys_code], ["Clock0 code", f.clock0_code], ["ACLK", fmt(f.aclk_hz, 0) + " Hz"], ["f_CAB", fmt(f.f_cab_hz, 6) + " Hz"], ["Predicted", fmt(b.predicted_hz, 6) + " Hz"]]),
          h("div", { class: "table-wrap" }, blocks)),
        h("div", { class: "block" }, h("h3", {}, "SPICE check"),
          sc ? kv([["Simulator", sc.simulator], ["Simulated", fmt(sc.simulated_hz, 4) + " Hz"], ["Error vs measured", signed(sc.error_vs_measured_pct, 3) + " %"], ["Result", h("span", { class: "badge " + (sc.ok ? "pass" : "fail") }, sc.ok ? "within 3 %" : "outside 3 %")], ["Detail", sc.detail]])
            : h("p", { class: "muted" }, rec.spice ? "Not checked when logged." : "This record has no SPICE netlist (the CAB clock was unknown), so there is no PCB equivalent."))));
  }

  function tabSpice(rec, panel, seq, id) {
    const s = rec.spice;
    if (!s) { fill(panel, notice("This record has no SPICE netlist (the CAB clock was unknown when it was logged).", "info")); return; }
    const copy = h("button", { type: "button", class: "secondary", onclick: async () => {
      try { await navigator.clipboard.writeText(s.netlist); copy.textContent = "Copied"; } catch (_) { copy.textContent = "Copy failed"; }
      setTimeout(() => { copy.textContent = "Copy netlist"; }, 1500);
    } }, "Copy netlist");
    const nets = Object.entries(s.nets).map(([net, pins]) => ({ net, pins: pins.join(", "), n: pins.length }));
    fill(panel, 
      h("div", { class: "cards" },
        card("Ideal equivalent", fmt(s.ideal_hz, 4) + " Hz", "exact capacitor ratios"),
        card("With E96/E12 values", fmt(s.predicted_hz, 4) + " Hz", signed(100 * (s.predicted_hz / s.ideal_hz - 1), 3) + " % from ideal"),
        card("Components", String(s.components.length), nets.length + " nets")),
      h("div", { class: "detail-grid" },
        h("div", { class: "block wide" },
          h("div", { class: "section-head" }, h("h3", {}, "Netlist"),
            h("div", { class: "actions" }, copy, h("a", { class: "button secondary", href: API + "/circuits/" + encodeURIComponent(id) + "/netlist?include=all", download: id + ".cir" }, "Download .cir"))),
          h("pre", { class: "code", tabindex: "0", "aria-label": "SPICE netlist" }, s.netlist)),
        h("div", { class: "block" }, h("h3", {}, "Components"),
          table([
            { label: "Ref", key: "reference" }, { label: "Kind", key: "kind" }, { label: "Value", key: "value" },
            { label: "Pins (pin → net)", render: (c) => c.pins.map((p) => p[0] + "→" + p[1]).join("  ") },
            { label: "Part", key: "part" },
          ], s.components, "Components")),
        h("div", { class: "block" }, h("h3", {}, "Connections"),
          table([{ label: "Net", key: "net" }, { label: "Pins", key: "pins" }, { label: "Count", key: "n", num: true, digits: 0 }], nets, "Nets")),
        h("div", { class: "block wide" }, h("h3", {}, "Notes"), h("ul", { class: "obs" }, s.notes.map((n) => h("li", {}, n))))));
  }

  // ---------------------------------------------------------------- scope
  const NICE = [1, 2, 5];
  function niceSteps(lo, hi) {
    const out = [];
    for (let e = Math.floor(Math.log10(lo)) - 1; e <= Math.ceil(Math.log10(hi)) + 1; e++) {
      for (const m of NICE) { const v = m * Math.pow(10, e); if (v >= lo * 0.999 && v <= hi * 1.001) out.push(v); }
    }
    return out;
  }
  function niceNearest(v) {
    let best = v, d = Infinity;
    for (const s of niceSteps(v / 20, v * 20)) { const e = Math.abs(Math.log(s / v)); if (e < d) { d = e; best = s; } }
    return best;
  }
  function niceAtLeast(v) { for (const s of niceSteps(v / 20, v * 20)) if (s >= v * 0.999) return s; return v; }
  function eng(v, unit) {
    const a = Math.abs(v);
    const [s, p] = a >= 1 ? [1, ""] : a >= 1e-3 ? [1e-3, "m"] : a >= 1e-6 ? [1e-6, "µ"] : [1e-9, "n"];
    const x = v / s;
    return (Math.abs(x) >= 100 ? x.toFixed(0) : Math.abs(x) >= 10 ? x.toFixed(1) : x.toFixed(2)) + " " + p + unit;
  }

  function tabScope(rec, panel, seq, id) {
    if (!rec.spice) { fill(panel, notice("No SPICE netlist, so no waveforms: the chip itself is only measured as a frequency (" + fmt(rec.behaviour.measured_hz, 4) + " Hz).", "info")); return; }
    const periodsSel = h("select", { id: "s-periods" }, [5, 10, 20, 50, 100].map((p) => h("option", { value: String(p) }, p + " periods")));
    periodsSel.value = scopeState.periods;
    const host = h("div");
    fill(panel, 
      notice("SPICE waveforms of the PCB equivalent (ngspice transient after start-up), not a scope capture from the FPAA. The chip itself is measured only as a frequency: " + fmt(rec.behaviour.measured_hz, 4) + " Hz ± " + fmt(rec.behaviour.uncertainty_hz, 4) + " Hz. Amplitude and distortion here are the PCB limiter's, not the chip's.", "info"),
      h("div", { class: "actions" }, h("label", { for: "s-periods", class: "muted small" }, "Window "), periodsSel),
      host);
    periodsSel.addEventListener("change", () => { scopeState.periods = periodsSel.value; load(); });
    function load() {
      fill(host, pendingNote("Simulating in ngspice (queued on the worker pool)…"));
      pollJob("/circuits/" + encodeURIComponent(id) + "/waveforms?include=all&periods=" + scopeState.periods, seq,
        () => fill(host, pendingNote("Simulating in ngspice (queued on the worker pool)…")),
        (w) => drawScope(host, w, rec),
        (e) => fill(host, errorBlock(e)));
    }
    load();
  }
  const scopeState = { periods: "10" };

  function drawScope(host, w, rec) {
    const names = Object.keys(w.traces);
    const t = w.t_s;
    const span = t[t.length - 1] - t[0];
    let vmax = 0;
    for (const n of names) for (const v of w.traces[n]) vmax = Math.max(vmax, Math.abs(v));
    const st = {
      tdiv: niceNearest(span / 10),
      vdiv: niceAtLeast(Math.max(vmax, 1e-3) / 3.5),
      pos: 0,
      on: Object.fromEntries(names.map((n) => [n, true])),
      cursors: [span * 0.25, span * 0.25 + 1 / (w.freq_hz || 1)],
      active: 0,
    };
    const canvas = h("canvas", { width: "1000", height: "640", tabindex: "0", role: "img", "aria-label": "Oscilloscope view of the simulated waveforms" });
    const tSel = h("select", { id: "s-tdiv" }, niceSteps(span / 200, span).map((v) => h("option", { value: String(v) }, eng(v, "s") + "/div")));
    const vSel = h("select", { id: "s-vdiv" }, niceSteps(0.001, 5).map((v) => h("option", { value: String(v) }, eng(v, "V") + "/div")));
    tSel.value = String(st.tdiv);
    vSel.value = String(st.vdiv);
    const pos = h("input", { id: "s-pos", type: "range", min: "0", max: "1000", value: "0", "aria-label": "Horizontal position" });
    const readout = h("div", { class: "readout", "aria-live": "polite" });
    const toggles = names.map((n, i) => {
      const cb = h("input", { type: "checkbox", checked: true, id: "tr-" + n });
      cb.addEventListener("change", () => { st.on[n] = cb.checked; draw(); });
      return h("label", { class: "trace-toggle", for: "tr-" + n }, cb, h("span", { class: "swatch", "aria-hidden": "true", "data-colour": TRACE_COLOURS[i % 4] }), n + " · Vpp " + eng(w.vpp[n] || 0, "V"));
    });
    const cursorBtns = [0, 1].map((k) => h("button", { type: "button", class: k === 0 ? "" : "secondary", "aria-pressed": k === 0 ? "true" : "false", onclick: () => setActive(k) }, "Cursor " + "AB"[k]));
    function setActive(k) {
      st.active = k;
      cursorBtns.forEach((b, i) => { b.className = i === k ? "" : "secondary"; b.setAttribute("aria-pressed", i === k ? "true" : "false"); });
      canvas.focus();
    }
    tSel.addEventListener("change", () => { st.tdiv = Number(tSel.value); draw(); });
    vSel.addEventListener("change", () => { st.vdiv = Number(vSel.value); draw(); });
    pos.addEventListener("input", () => { st.pos = Number(pos.value) / 1000; draw(); });
    fill(host, h("div", { class: "scope" },
      h("div", { class: "scope-screen" }, canvas),
      h("div", { class: "scope-controls" },
        h("label", { for: "s-tdiv" }, "Time / div", tSel),
        h("label", { for: "s-vdiv" }, "Volts / div", vSel),
        h("label", { for: "s-pos" }, "Position", pos),
        h("div", { class: "label" }, "Traces"), toggles,
        h("div", { class: "actions" }, cursorBtns),
        h("div", { class: "muted small" }, "Click or drag on the screen to place the active cursor; arrow keys move it (Shift: one division), A/B select it."),
        readout)));
    for (const sw of host.querySelectorAll(".swatch")) sw.style.background = sw.dataset.colour;

    const ctx = canvas.getContext("2d");
    const W = canvas.width, H = canvas.height, DX = 10, DY = 8;
    function window0() { const win = st.tdiv * DX; return Math.max(0, (span - win) * st.pos); }
    function xOf(tt) { return ((tt - window0()) / (st.tdiv * DX)) * W; }
    function yOf(v) { return H / 2 - (v / (st.vdiv * DY)) * H; }
    function valueAt(n, tt) {
      const tr = w.traces[n];
      const k = Math.max(0, Math.min(t.length - 2, Math.floor(((tt - t[0]) / span) * (t.length - 1))));
      const f = (tt - t[k]) / ((t[k + 1] - t[k]) || 1);
      return tr[k] + Math.max(0, Math.min(1, f)) * (tr[k + 1] - tr[k]);
    }
    function draw() {
      ctx.fillStyle = "#050a07";
      ctx.fillRect(0, 0, W, H);
      ctx.lineWidth = 1;
      for (let i = 0; i <= DX; i++) {
        ctx.strokeStyle = i === DX / 2 ? "rgba(120,200,140,0.40)" : "rgba(120,200,140,0.16)";
        ctx.beginPath(); ctx.moveTo((i * W) / DX + 0.5, 0); ctx.lineTo((i * W) / DX + 0.5, H); ctx.stroke();
      }
      for (let j = 0; j <= DY; j++) {
        ctx.strokeStyle = j === DY / 2 ? "rgba(120,200,140,0.40)" : "rgba(120,200,140,0.16)";
        ctx.beginPath(); ctx.moveTo(0, (j * H) / DY + 0.5); ctx.lineTo(W, (j * H) / DY + 0.5); ctx.stroke();
      }
      ctx.strokeStyle = "rgba(120,200,140,0.30)";
      for (let i = 0; i < DX * 5; i++) { const x = (i * W) / (DX * 5); ctx.beginPath(); ctx.moveTo(x, H / 2 - 4); ctx.lineTo(x, H / 2 + 4); ctx.stroke(); }
      for (let j = 0; j < DY * 5; j++) { const y = (j * H) / (DY * 5); ctx.beginPath(); ctx.moveTo(W / 2 - 4, y); ctx.lineTo(W / 2 + 4, y); ctx.stroke(); }
      names.forEach((n, i) => {
        if (!st.on[n]) return;
        ctx.strokeStyle = TRACE_COLOURS[i % 4];
        ctx.lineWidth = 2;
        ctx.shadowColor = TRACE_COLOURS[i % 4];
        ctx.shadowBlur = 6;
        ctx.beginPath();
        let started = false;
        const tr = w.traces[n];
        for (let k = 0; k < t.length; k++) {
          const x = xOf(t[k]);
          if (x < -2 || x > W + 2) { started = false; continue; }
          const y = yOf(tr[k]);
          if (!started) { ctx.moveTo(x, y); started = true; } else ctx.lineTo(x, y);
        }
        ctx.stroke();
        ctx.shadowBlur = 0;
      });
      st.cursors.forEach((c, k) => {
        const x = xOf(c);
        ctx.strokeStyle = k === st.active ? "#ffffff" : "rgba(255,255,255,0.55)";
        ctx.setLineDash([6, 5]);
        ctx.lineWidth = 1.5;
        ctx.beginPath(); ctx.moveTo(x, 0); ctx.lineTo(x, H); ctx.stroke();
        ctx.setLineDash([]);
        ctx.fillStyle = "#ffffff";
        ctx.font = "16px monospace";
        ctx.fillText("AB"[k], x + 4, 18);
      });
      ctx.fillStyle = "rgba(200,240,210,0.85)";
      ctx.font = "15px monospace";
      ctx.fillText(eng(st.tdiv, "s") + "/div   " + eng(st.vdiv, "V") + "/div   SPICE (PCB equivalent)", 10, H - 10);
      const dt = Math.abs(st.cursors[1] - st.cursors[0]);
      const rows = [
        ["Simulated f", fmt(w.freq_hz, 4) + " Hz"],
        ["Chip measured f", fmt(rec.behaviour.measured_hz, 4) + " Hz"],
        ["Sim vs chip", signed(w.freq_error_vs_measured_pct, 3) + " %"],
        ["t(A)", eng(st.cursors[0], "s")],
        ["t(B)", eng(st.cursors[1], "s")],
        ["Δt", eng(dt, "s")],
        ["1/Δt", dt > 0 ? fmt(1 / dt, 4) + " Hz" : "–"],
      ];
      for (const n of names) if (st.on[n]) rows.push([n + " A/B", eng(valueAt(n, st.cursors[0]), "V") + " / " + eng(valueAt(n, st.cursors[1]), "V")]);
      fill(readout, ...rows.map(([k, v]) => h("div", {}, h("span", { class: "muted" }, k), h("span", {}, v))));
      canvas.setAttribute("aria-label", "Simulated waveforms " + names.join(", ") + ": frequency " + fmt(w.freq_hz, 4) + " Hz, " + names.map((n) => n + " " + eng(w.vpp[n] || 0, "V") + " peak to peak").join(", ") + ". Cursor delta " + eng(dt, "s") + ".");
    }
    function placeCursor(ev) {
      const r = canvas.getBoundingClientRect();
      const x = ((ev.clientX - r.left) / r.width) * W;
      st.cursors[st.active] = Math.max(0, Math.min(span, window0() + (x / W) * st.tdiv * DX));
      draw();
    }
    let dragging = false;
    canvas.addEventListener("pointerdown", (ev) => {
      const r = canvas.getBoundingClientRect();
      const x = ((ev.clientX - r.left) / r.width) * W;
      const d = st.cursors.map((c) => Math.abs(xOf(c) - x));
      st.active = d[0] <= d[1] ? 0 : 1;
      setActive(st.active);
      dragging = true;
      canvas.setPointerCapture(ev.pointerId);
      placeCursor(ev);
    });
    canvas.addEventListener("pointermove", (ev) => { if (dragging) placeCursor(ev); });
    canvas.addEventListener("pointerup", () => { dragging = false; });
    canvas.addEventListener("keydown", (ev) => {
      const step = ev.shiftKey ? st.tdiv : st.tdiv / 50;
      if (ev.key === "ArrowRight") st.cursors[st.active] = Math.min(span, st.cursors[st.active] + step);
      else if (ev.key === "ArrowLeft") st.cursors[st.active] = Math.max(0, st.cursors[st.active] - step);
      else if (ev.key === "a" || ev.key === "A") setActive(0);
      else if (ev.key === "b" || ev.key === "B") setActive(1);
      else return;
      ev.preventDefault();
      draw();
    });
    draw();
  }

  // ---------------------------------------------------------------- PCB
  const LAYERS = [["layer-top", "Top copper (red)"], ["layer-bottom", "Bottom copper (blue)"], ["pads", "Pads"], ["vias", "Vias"], ["silkscreen", "Silkscreen"], ["ratsnest", "Ratsnest (unrouted)"], ["outline", "Board outline"]];

  function tabPcb(rec, panel, seq, id) {
    if (!rec.spice) { fill(panel, notice("No SPICE netlist, so no PCB equivalent for this record.", "info")); return; }
    const host = h("div");
    const bomHost = h("div");
    fill(panel, host, bomHost);
    pollJob("/circuits/" + encodeURIComponent(id) + "/pcb?include=all", seq,
      () => fill(host, pendingNote("Placing and autorouting (worker pool)…")),
      async (layout) => {
        let svgText = "";
        try {
          const r = await fetch(API + "/circuits/" + encodeURIComponent(id) + "/pcb.svg?include=all", { credentials: "same-origin", headers: token ? { Authorization: "Bearer " + token } : {} });
          svgText = r.ok ? await r.text() : "";
        } catch (_) { svgText = ""; }
        if (seq !== renderSeq) return;
        drawPcb(host, layout, svgText, id);
      },
      (e) => fill(host, errorBlock(e)));
    api("/circuits/" + encodeURIComponent(id) + "/bom?include=all").then((r) => { if (seq === renderSeq) drawBom(bomHost, r.body); }).catch((e) => fill(bomHost, errorBlock(e)));
  }

  function drawPcb(host, L, svgText, id) {
    const viewBox = h("div", { class: "pcb-view", tabindex: "0", role: "group", "aria-label": "PCB layout: drag to pan, mouse wheel or + and - to zoom, 0 to fit" });
    const doc = new DOMParser().parseFromString(svgText, "image/svg+xml");
    const svg = doc.documentElement && doc.documentElement.nodeName === "svg" ? document.importNode(doc.documentElement, true) : null;
    if (svg) {
      svg.removeAttribute("width");
      svg.removeAttribute("height");
      svg.setAttribute("preserveAspectRatio", "xMidYMid meet");
      viewBox.append(svg);
    } else viewBox.append(h("p", { class: "muted" }, "SVG unavailable"));
    const vb0 = svg ? svg.getAttribute("viewBox").split(/\s+/).map(Number) : [0, 0, 1, 1];
    let vb = vb0.slice();
    function apply() { if (svg) svg.setAttribute("viewBox", vb.map((v) => v.toFixed(3)).join(" ")); }
    function zoom(f, cx, cy) {
      const nx = vb[2] * f, ny = vb[3] * f;
      if (nx < vb0[2] / 40 || nx > vb0[2] * 4) return;
      vb = [cx - (cx - vb[0]) * f, cy - (cy - vb[1]) * f, nx, ny];
      apply();
    }
    viewBox.addEventListener("wheel", (e) => {
      e.preventDefault();
      const r = viewBox.getBoundingClientRect();
      const cx = vb[0] + ((e.clientX - r.left) / r.width) * vb[2];
      const cy = vb[1] + ((e.clientY - r.top) / r.height) * vb[3];
      zoom(e.deltaY > 0 ? 1.15 : 1 / 1.15, cx, cy);
    }, { passive: false });
    let drag = null;
    viewBox.addEventListener("pointerdown", (e) => { drag = { x: e.clientX, y: e.clientY, vb: vb.slice() }; viewBox.classList.add("dragging"); viewBox.setPointerCapture(e.pointerId); });
    viewBox.addEventListener("pointermove", (e) => {
      if (!drag) return;
      const r = viewBox.getBoundingClientRect();
      const s = Math.max(vb[2] / r.width, vb[3] / r.height);
      vb = [drag.vb[0] - (e.clientX - drag.x) * s, drag.vb[1] - (e.clientY - drag.y) * s, vb[2], vb[3]];
      apply();
    });
    viewBox.addEventListener("pointerup", () => { drag = null; viewBox.classList.remove("dragging"); });
    viewBox.addEventListener("keydown", (e) => {
      const cx = vb[0] + vb[2] / 2, cy = vb[1] + vb[3] / 2, step = vb[2] / 10;
      if (e.key === "+" || e.key === "=") zoom(1 / 1.25, cx, cy);
      else if (e.key === "-") zoom(1.25, cx, cy);
      else if (e.key === "0") { vb = vb0.slice(); apply(); }
      else if (e.key === "ArrowLeft") { vb[0] -= step; apply(); }
      else if (e.key === "ArrowRight") { vb[0] += step; apply(); }
      else if (e.key === "ArrowUp") { vb[1] -= step; apply(); }
      else if (e.key === "ArrowDown") { vb[1] += step; apply(); }
      else return;
      e.preventDefault();
    });
    const toggles = h("fieldset", { class: "layer-toggles block" }, h("legend", { class: "label" }, "Layers"), LAYERS.map(([gid, label]) => {
      const cb = h("input", { type: "checkbox", checked: true, id: "ly-" + gid });
      cb.addEventListener("change", () => { const g = svg && svg.querySelector("#" + gid); if (g) g.setAttribute("visibility", cb.checked ? "visible" : "hidden"); });
      return h("label", { for: "ly-" + gid }, cb, label);
    }));
    const s = L.stats;
    const drc = L.drc;
    const enc = encodeURIComponent(id);
    fill(host, 
      h("div", { class: "cards" },
        card("Routed", fmt(s.routed_pct, 1) + " %", s.connections_routed + " of " + s.connections_total + " connections, " + s.nets_routed + "/" + s.nets_total + " nets"),
        card("Board", fmt(L.board.w_mm, 1) + " × " + fmt(L.board.h_mm, 1) + " mm", L.board.layers + " layers"),
        card("Copper", fmt(s.length_mm, 1) + " mm", s.vias + " vias, " + L.rules.track_mm + " mm tracks"),
        card("DRC", drc.ok ? "clean" : drc.violations.length + " issue(s)", "clearance " + L.rules.clearance_mm + " mm, edge " + L.rules.edge_clearance_mm + " mm")),
      h("div", { class: "pcb-wrap" }, viewBox,
        h("div", { class: "scope-controls" },
          toggles,
          h("div", { class: "actions" },
            h("button", { type: "button", class: "secondary", "aria-label": "Zoom in", onclick: () => zoom(1 / 1.25, vb[0] + vb[2] / 2, vb[1] + vb[3] / 2) }, "+"),
            h("button", { type: "button", class: "secondary", "aria-label": "Zoom out", onclick: () => zoom(1.25, vb[0] + vb[2] / 2, vb[1] + vb[3] / 2) }, "−"),
            h("button", { type: "button", class: "secondary", onclick: () => { vb = vb0.slice(); apply(); } }, "Fit")),
          h("div", { class: "actions" },
            h("a", { class: "button secondary", href: API + "/circuits/" + enc + "/pcb.svg?include=all", download: id + ".svg" }, "SVG"),
            h("a", { class: "button secondary", href: API + "/circuits/" + enc + "/pcb.kicad.net?include=all", download: id + ".net" }, "KiCad .net"),
            h("a", { class: "button secondary", href: API + "/circuits/" + enc + "/pcb?include=all", download: id + "-layout.json" }, "Layout JSON")),
          L.unrouted.length ? notice("Unrouted: " + L.unrouted.map((u) => u.net + " (" + u.pads.join(", ") + "): " + u.reason).join("; "), "bad") : h("div", { class: "muted small" }, "Every net is routed."),
          drc.ok ? null : h("ul", { class: "obs" }, drc.violations.slice(0, 20).map((v) => h("li", {}, v.kind + " " + v.nets.join("/") + " at (" + v.x + ", " + v.y + ") " + v.distance_mm + " < " + v.required_mm + " mm"))))),
      h("details", {}, h("summary", {}, "Placement and notes"),
        h("ul", { class: "obs" }, L.notes.map((n) => h("li", {}, n))),
        table([{ label: "Ref", key: "ref" }, { label: "Footprint", key: "footprint" }, { label: "Value", key: "value" }, { label: "x mm", key: "x", num: true, digits: 2 }, { label: "y mm", key: "y", num: true, digits: 2 }, { label: "Rot", key: "rot", num: true, digits: 0 }], L.components, "Placement")));
  }

  function drawBom(host, b) {
    fill(host, h("div", { class: "block" },
      h("div", { class: "section-head" }, h("h3", {}, "Bill of materials"), h("span", { class: "pill" }, "≈ £" + fmt(b.total_gbp, 2) + " per board (estimate)")),
      table([
        { label: "Reference", key: "reference" }, { label: "Value", key: "value" }, { label: "Part", key: "part" },
        { label: "Footprint", key: "footprint" }, { label: "Qty", key: "qty", num: true, digits: 0 },
        { label: "Unit £", key: "unit_gbp", num: true, digits: 2 }, { label: "Line £", key: "line_gbp", num: true, digits: 2 },
      ], b.lines, "Bill of materials"),
      h("p", { class: "muted small" }, "Parts £" + fmt(b.parts_gbp, 2) + " + bare board £" + fmt(b.board_gbp, 2) + ". " + b.price_basis),
      h("ul", { class: "obs small" }, b.notes.map((n) => h("li", {}, n))),
      h("details", {}, h("summary", {}, "Price table"), table([{ label: "Item", key: "item" }, { label: "Unit £", key: "unit_gbp", num: true, digits: 2 }, { label: "Covers", key: "covers" }], b.price_table, "Price table"))));
  }

  // ---------------------------------------------------------------- compare
  async function tabCompare(rec, panel, seq, id) {
    const r = await api("/circuits/" + encodeURIComponent(id) + "/comparison?include=all");
    if (seq !== renderSeq) return;
    const c = r.body;
    const f = c.fpaa, s = c.software, d = c.deltas;
    const pass = /^PASS/.test(c.verdicts.functional);
    fill(panel, 
      c.substrate === "fpaa_hardware" ? null : notice("Simulated board: every FPAA number below comes from a model.", ""),
      h("div", { class: "cards" },
        card("Frequency (FPAA)", fmt(f.measured_hz, 4) + " Hz", "requested " + fmt(f.requested_hz, 4) + " Hz, error " + signed(f.error_vs_requested_pct, 3) + " %"),
        card("Uncertainty", "± " + fmt(f.uncertainty_hz, 4) + " Hz", "one standard deviation"),
        card("Write latency", fmt(f.write_us, 0) + " µs", "capacitor-only update, off the step path"),
        card("Reward", fmt(f.reward, 3) + " vs " + fmt(s.reward, 3), "Δ " + signed(d.reward, 3) + " (FPAA − software)"),
        card("CPU per tick", fmt(f.cpu_ns_per_tick, 0) + " vs " + fmt(s.cpu_ns_per_tick, 0) + " ns", "Δ " + signed(d.cpu, 0) + " ns: " + d.cpu_note)),
      h("div", { class: "detail-grid" },
        h("div", { class: "block wide" }, h("h3", {}, "Observations"), h("ul", { class: "obs" }, c.observations.map((o) => h("li", {}, o)))),
        h("div", { class: "block" }, h("h3", {}, "Verdicts"),
          kv([["Functional", h("span", {}, h("span", { class: "badge " + (pass ? "pass" : "fail") }, pass ? "pass" : "fail"), " ", c.verdicts.functional)],
            ["Biological fidelity", c.verdicts.bio_fidelity]])),
        h("div", { class: "block" }, h("h3", {}, "Sources"), kv([["Software reward", s.reward_source], ["CPU", s.cpu_source], ["Write latency", f.write_us_source]]))),
      h("h3", {}, "Same-seed experiment arms (FPAA arm against software arm)"),
      c.arm_comparisons.length ? armTable(c.arm_comparisons) : h("p", { class: "muted" }, "No loop experiments with matching software arms in AMES_RESULTS_DIR."));
  }

  function armTable(arms) {
    return h("div", {}, table([
      { label: "FPAA arm", render: (a) => h("a", { class: "row-link", href: "#/experiments/" + encodeURIComponent(a.fpaa) }, a.fpaa) },
      { label: "Kind", render: (a) => h("span", { class: "badge " + (a.fpaa_arm_kind === "pika" ? "hw" : "sim") }, a.fpaa_arm_kind === "pika" ? "Pi.Ka hardware" : "simulated board") },
      { label: "Software arm", render: (a) => h("a", { class: "row-link", href: "#/experiments/" + encodeURIComponent(a.software) }, a.software) },
      { label: "Seed", key: "seed", num: true, digits: 0 },
      { label: "Step us FPAA", render: (a) => fmt(a.mean_step_us.fpaa, 1), num: true },
      { label: "Step us SW", render: (a) => fmt(a.mean_step_us.software, 1), num: true },
      { label: "Δ step %", render: (a) => signed(a.mean_step_us.delta_pct, 1), num: true },
      { label: "Fitness late FPAA/SW", render: (a) => fmt(a.mean_fitness_late.fpaa, 3) + " / " + fmt(a.mean_fitness_late.software, 3) },
      { label: "Healthy layers FPAA/SW", render: (a) => a.healthy_layers.fpaa + " / " + a.healthy_layers.software },
    ], arms, "Arm comparisons"),
    h("details", {}, h("summary", {}, "Per-layer health and fitness"),
      arms.map((a) => h("div", { class: "block" }, h("h3", {}, a.fpaa + " vs " + a.software),
        table([
          { label: "Layer", key: "layer", num: true, digits: 0 },
          { label: "FPAA kernel", render: (l) => fmtAny(l.fpaa.kernel) },
          { label: "FPAA health", render: (l) => fmtAny(l.fpaa.health) },
          { label: "SW kernel", render: (l) => fmtAny(l.software.kernel) },
          { label: "SW health", render: (l) => fmtAny(l.software.health) },
          { label: "Fitness late FPAA", render: (l) => fmt(l.fpaa.fitness_late, 3), num: true },
          { label: "Fitness late SW", render: (l) => fmt(l.software.fitness_late, 3), num: true },
          { label: "Δ", render: (l) => signed(l.delta_fitness_late, 3), num: true },
          { label: "Dominant Hz FPAA/SW", render: (l) => fmt(l.fpaa.dominant_hz, 2) + " / " + fmt(l.software.dominant_hz, 2) },
        ], a.per_layer)))));
  }

  // ---------------------------------------------------------------- experiments
  async function renderExperiments(seq, target) {
    const [r, cmp] = await Promise.all([api("/experiments"), api("/comparisons")]);
    if (seq !== renderSeq) return;
    setStatus("auth-status", "Access ok", "ok");
    const items = r.body;
    fill(target, 
      h("div", { class: "section-head" }, h("h2", { class: "section-title" }, "Experiments"), h("button", { class: "secondary", type: "button", onclick: () => refresh(true) }, "Refresh")),
      items.length ? table([
        { label: "Name", render: (e) => h("a", { class: "row-link", href: "#/experiments/" + encodeURIComponent(e.name) }, e.name) },
        { label: "Kind", render: (e) => h("span", { class: "badge kind" }, e.kind) },
        { label: "Arm", render: (e) => fmtAny(e.arm) },
        { label: "Seed", key: "seed", num: true, digits: 0 },
        { label: "Seconds", key: "seconds", num: true, digits: 0 },
        { label: "Healthy layers", render: (e) => e.layers_total !== undefined && e.healthy_layers !== undefined ? e.healthy_layers + " / " + e.layers_total : "–" },
        { label: "Mean fitness late", key: "mean_fitness_late", num: true, digits: 3 },
        { label: "Step us", key: "mean_step_us", num: true, digits: 1 },
        { label: "Modified", render: (e) => when(e.modified_unix_s) },
      ], items, "Experiments") : h("p", { class: "muted" }, "No experiments: set AMES_RESULTS_DIR to the directory of fpaa_orchestrator_loop --json outputs and decision logs."),
      h("h3", {}, "Same-seed comparisons"),
      cmp.body.length ? armTable(cmp.body) : h("p", { class: "muted" }, "No FPAA arm has a software arm with the same configuration yet."));
    live.refresh = true;
  }

  async function renderExperiment(seq) {
    const r = await api("/experiments/" + encodeURIComponent(route.name));
    if (seq !== renderSeq) return;
    const e = r.body;
    const parts = [h("div", { class: "detail-head" }, h("a", { href: "#/experiments", class: "button secondary" }, "← Experiments"), h("h2", {}, e.name), h("span", { class: "badge kind big" }, e.kind))];
    if (e.kind === "loop") {
      const d = e.data;
      parts.push(h("div", { class: "cards" },
        card("Arm", String(d.arm), "model " + d.model + ", " + d.layers + " layers"),
        card("Seed", String(d.seed), d.seconds + " s simulated, " + fmt(d.wall_s, 1) + " s wall"),
        card("Step", fmt(d.mean_step_us, 1) + " µs", "mean Runner step"),
        card("Events applied", String(d.applied_events), e.summary.frames_dropped !== null && e.summary.frames_dropped !== undefined ? e.summary.frames_dropped + " frames dropped" : "")));
      parts.push(table([
        { label: "Layer", key: "layer", num: true, digits: 0 },
        { label: "Kernel", render: (l) => l.kernel || "–" },
        { label: "Health", render: (l) => l.stats.health },
        { label: "Rate Hz", render: (l) => fmt(l.stats.rate_hz, 2), num: true },
        { label: "Dominant Hz", render: (l) => fmt(l.stats.dominant_hz, 2), num: true },
        { label: "Rhythm Hz", render: (l) => fmt(l.rhythm.freq_hz, 2), num: true },
        { label: "Amplitude", render: (l) => fmt(l.rhythm.amplitude, 2), num: true },
        { label: "Fitness early", render: (l) => fmt(l.fitness_early, 3), num: true },
        { label: "Fitness late", render: (l) => fmt(l.fitness_late, 3), num: true },
        { label: "Accepted / rejected", render: (l) => l.accepted + " / " + l.rejected },
      ], d.per_layer, "Per layer"));
      if (d.orchestrator) parts.push(h("p", { class: "muted small mono" }, String(d.orchestrator)));
    } else if (e.kind === "decisions") {
      const s = e.summary;
      parts.push(h("div", { class: "cards" },
        card("Decisions", String(s.lines), "ticks " + s.first_tick + "–" + s.last_tick),
        card("Board errors", String(s.board_errors), s.board || ""),
        card("Circuits logged", String(s.circuits_logged.length), s.circuits_logged.join(", ")),
        card("Slots in use at end", String(s.slots_in_use.length), s.slots_in_use.map((x) => "chip " + x[0] + " CAB " + x[1]).join(", "))));
      parts.push(h("div", { class: "pill-row" }, Object.entries(s.events).map(([k, v]) => h("span", { class: "pill" }, k + " " + v))));
      parts.push(table([
        { label: "Layer", key: "layer", num: true, digits: 0 },
        { label: "Kernel at end", render: (l) => l.kernel || "–" },
        { label: "Slot", render: (l) => l.slot ? "chip " + l.slot[0] + " CAB " + l.slot[1] : "–" },
        { label: "Demand", render: (l) => (l.demand || "–") + (l.demand_base_hz ? " @ " + fmt(l.demand_base_hz, 2) + " Hz" : "") },
        { label: "Context", render: (l) => l.context || "–" },
        { label: "Mean primary by kernel", render: (l) => Object.entries(l.mean_primary_by_kernel).map(([k, v]) => k + " " + fmt(v, 3) + " (" + l.windows_by_kernel[k] + ")").join(", ") || "–" },
        { label: "Wanted FPAA, no slot", render: (l) => l.fpaa_wanted_no_slot ? "yes" : "no" },
      ], Object.values(s.layers), "Layers"));
      parts.push(h("h3", {}, "Kernels unavailable"), table([{ label: "Kernel", render: (x) => x[0] }, { label: "Reason", render: (x) => x[1] }], Object.entries(s.kernels_unavailable)));
    } else {
      parts.push(kv(Object.entries(e.summary).filter(([, v]) => typeof v !== "object" || v === null)));
    }
    parts.push(h("details", {}, h("summary", {}, "Raw JSON"), h("pre", { class: "code" }, JSON.stringify(e.data || e.summary, null, 2))));
    fill(view, ...parts);
  }

  // ---------------------------------------------------------------- fleet
  async function renderFleet(seq, target) {
    const [b, c] = await Promise.all([api("/fpaa/boards"), api("/capacity")]);
    if (seq !== renderSeq) return;
    setStatus("auth-status", "Access ok", "ok");
    const boards = b.body.boards;
    const cap = c.body;
    const nodes = cap.by_node;
    const leases = [];
    for (const bd of boards) for (const l of bd.leases) leases.push(Object.assign({ board_id: bd.board_id, board_live: bd.live }, l));
    const parts = [
      h("div", { class: "section-head" }, h("h2", { class: "section-title" }, "Fleet"), h("button", { class: "secondary", type: "button", onclick: () => refresh(true) }, "Refresh")),
      h("div", { class: "cards" },
        card("Boards", b.body.live + " live", b.body.stale + " stale"),
        card("Slots", cap.slots.in_use + " / " + cap.slots.total, "in use / total (" + cap.slots.source + ")"),
        card("Nodes", String(nodes.filter((n) => n.live).length) + " live", nodes.length + " known"),
        card("Unmet demand", String(cap.demand_unmet), "layers wanting an FPAA with no slot (" + cap.demand_unmet_source + ")"),
        card("Leases", String(leases.length), "from heartbeats"),
        card("Packing", boards.length ? (100 * boards.filter((x) => x.live).reduce((a, x) => a + (x.packing_efficiency || 0), 0) / Math.max(1, boards.filter((x) => x.live).length)).toFixed(0) + " %" : "–", "mean over live boards; add boards only above " + (100 * cap.packing_threshold).toFixed(0) + " %")),
    ];
    parts.push(h("h3", {}, "Boards"), boards.length ? table([
      { label: "Board", render: (x) => h("div", {}, h("strong", {}, x.board_id), h("div", { class: "muted small mono" }, x.endpoint || "")) },
      { label: "Host", key: "host" },
      { label: "Status", render: (x) => h("span", { class: "badge " + (x.live ? "live" : "stale") }, x.status) },
      { label: "Slots", render: (x) => h("div", {}, x.slots_in_use + " / " + x.slots_total, progress(x.slots_total ? x.slots_in_use / x.slots_total : 0, x.board_id + " slots in use")) },
      { label: "Packing", render: (x) => h("div", {}, (100 * (x.packing_efficiency || 0)).toFixed(0) + " % (" + x.efficiency_source + ")", progress(x.packing_efficiency || 0, x.board_id + " packing efficiency")) },
      { label: "Resources in use", render: (x) => x.resources_total ? Object.entries(x.resources_total).map(([k, t]) => k + " " + fmtAny((x.resources_in_use || {})[k] || 0) + "/" + fmtAny(t)).join(", ") : "–" },
      { label: "Chips", key: "chips", num: true, digits: 0 },
      { label: "Health", render: (x) => x.healthy ? (x.needs_heal ? "needs heal" : "healthy") : "unhealthy" },
      { label: "Kernels", render: (x) => x.kernels_available.join(", ") || "–" },
      { label: "Heartbeat", render: (x) => ago(x.age_s) + " (every " + x.interval_s + " s)" },
      { label: "Version", render: (x) => x.version || "–" },
    ], boards, "Boards") : notice("No fpaa-gateway heartbeats yet. Gateways POST to " + API + "/fpaa/boards/heartbeat.", "info"));
    const circuits = [];
    for (const bd of boards) for (const c of bd.circuits || []) circuits.push(Object.assign({ board_id: bd.board_id, board_live: bd.live }, c));
    parts.push(h("h3", {}, "What runs on each board (CABs, circuits, consumers)"), circuits.length ? table([
      { label: "Board", key: "board_id" },
      { label: "Chip / CAB", render: (c) => c.chip + " / " + c.cab },
      { label: "Kernel", render: (c) => c.kernel || "–" },
      { label: "Circuit", render: (c) => h("span", { class: "mono small" }, c.circuit) },
      { label: "Consumers", render: (c) => h("div", {}, h("strong", {}, String(c.consumers)), c.consumer_nodes.length ? h("div", { class: "muted small" }, c.consumer_nodes.join(", ")) : null) },
      { label: "Shared", render: (c) => h("span", { class: "badge " + (c.shared ? "pass" : "kind") }, c.shared ? "shared" : "exclusive") },
    ], circuits, "Circuits on boards") : h("p", { class: "muted" }, "No board reports its circuits yet (heartbeat field circuits)."));
    parts.push(h("h3", {}, "Leases"), leases.length ? table([
      { label: "Lease", key: "lease_id" }, { label: "Node", key: "node_id" }, { label: "Board", key: "board_id" },
      { label: "Chip / CAB", render: (l) => l.chip + " / " + l.cab },
      { label: "Since", render: (l) => when(l.since_unix_s) }, { label: "TTL s", key: "ttl_s", num: true, digits: 0 },
      { label: "State", render: (l) => h("span", { class: "badge " + (l.expired || !l.board_live ? "stale" : "live") }, l.expired ? "expired" : l.board_live ? "active" : "board stale") },
    ], leases, "Leases") : h("p", { class: "muted" }, "No leases reported."));
    parts.push(h("h3", {}, "Nodes"), nodes.length ? table([
      { label: "Node", render: (n) => h("div", {}, h("strong", {}, n.node_id), h("div", { class: "muted small" }, n.network_id ? "network " + n.network_id : "")) },
      { label: "Host", key: "host" },
      { label: "Status", render: (n) => h("span", { class: "badge " + (n.live ? "live" : "stale") }, n.live ? "live" : "stale") },
      { label: "Layers", key: "layers_total", num: true, digits: 0 },
      { label: "FPAA served", key: "layers_fpaa_served", num: true, digits: 0 },
      { label: "Unserved", key: "layers_wanting_fpaa_unserved", num: true, digits: 0 },
      { label: "Kernels wanted", render: (n) => Object.entries(n.kernels_wanted).map(([k, v]) => k + "×" + v).join(", ") || "–" },
      { label: "Nearest board", render: (n) => n.nearest_board ? n.nearest_board.board_id + " " + fmt(n.nearest_board.rtt_ms, 1) + " ms" : "–" },
      { label: "Leases", key: "leases", num: true, digits: 0 },
      { label: "Unmet for", render: (n) => typeof n.unmet_for_s === "number" ? Math.round(n.unmet_for_s) + " s" : "–" },
      { label: "Report", render: (n) => ago(n.age_s) },
    ], nodes, "Nodes") : notice("No AARNN node demand reports yet. Nodes POST to " + API + "/fpaa/demand.", "info"));
    // RTT matrix
    const boardIds = boards.map((x) => x.board_id);
    if (nodes.length && boardIds.length) {
      const thr = 5;
      const rows = nodes.map((n) => h("tr", {}, h("th", { scope: "row" }, n.node_id), boardIds.map((bid) => {
        const ms = n.rtt_ms_to_boards[bid];
        return h("td", { class: "rtt-cell " + (typeof ms === "number" ? (ms > thr ? "rtt-far" : "rtt-ok") : "muted") }, typeof ms === "number" ? fmt(ms, 1) : "–");
      })));
      parts.push(h("h3", {}, "Round trip (ms), node to board"), h("div", { class: "table-wrap" }, h("table", {}, h("thead", {}, h("tr", {}, h("th", { scope: "col" }, "Node \\ board"), boardIds.map((x) => h("th", { scope: "col", class: "rtt-cell" }, x)))), h("tbody", {}, rows))));
    }
    parts.push(h("h3", {}, "Migration to hardware, per kernel"), migrationTable(cap.migration));
    parts.push(h("h3", {}, "Recommendations"), recommendationList(cap.recommendations));
    fill(target, ...parts);
    live.refresh = true;
  }

  function progress(frac, label) {
    const p = Math.max(0, Math.min(1, frac || 0));
    const bar = h("div", { class: "progress", role: "progressbar", "aria-valuemin": "0", "aria-valuemax": "100", "aria-valuenow": String(Math.round(p * 100)), "aria-label": label }, h("span", {}));
    bar.firstChild.style.width = (p * 100).toFixed(1) + "%";
    return bar;
  }

  function migrationTable(rows) {
    return table([
      { label: "Kernel", key: "kernel" },
      { label: "Hardware share", render: (m) => h("div", {}, m.hardware_share === null ? "–" : (100 * m.hardware_share).toFixed(0) + " %", progress(m.hardware_share || 0, m.kernel + " hardware share")) },
      { label: "Wanted", key: "wanted", num: true, digits: 0 },
      { label: "Hardware", key: "hardware", num: true, digits: 0 },
      { label: "Software", key: "software", num: true, digits: 0 },
      { label: "In hardware?", render: (m) => h("span", { class: "badge " + (m.available_in_hardware ? "pass" : "fail") }, m.available_in_hardware ? "available" : "not yet") },
      { label: "Source", key: "source" },
    ], rows, "Migration");
  }

  function recommendationList(recs) {
    if (!recs.length) return h("p", { class: "muted" }, "No recommendations: capacity meets reported demand.");
    return h("ul", { class: "obs" }, recs.map((r) => h("li", {}, h("span", { class: "badge kind" }, r.kind.replace(/_/g, " ")), " ", h("strong", {}, r.where), " · ", r.why)));
  }

  // ---------------------------------------------------------------- capacity
  async function renderCapacity(seq, target) {
    const r = await api("/capacity");
    if (seq !== renderSeq) return;
    setStatus("auth-status", "Access ok", "ok");
    const c = r.body;
    const boms = Object.entries(c.bom_cost_gbp).map(([k, v]) => ({ circuit: k, gbp: v }));
    fill(target, 
      h("div", { class: "section-head" }, h("h2", { class: "section-title" }, "Capacity"), h("button", { class: "secondary", type: "button", onclick: () => refresh(true) }, "Refresh")),
      h("div", { class: "cards" },
        card("Slots", c.slots.in_use + " / " + c.slots.total, "in use / total · source " + c.slots.source),
        card("Unmet demand", String(c.demand_unmet), "source " + c.demand_unmet_source),
        card("Kernels unavailable", String(c.kernels_unavailable.length), "no hardware implementation yet"),
        card("Board errors", String(c.board_errors_total), "fallbacks, unusable boards, unhealthy heartbeats"),
        card("PCB candidates", String(c.pcb_candidates.length), "hardware circuits with a stable improvement"),
        card("Alternative circuits", String(c.alternative_circuits.length), "better than the one in use")),
      h("h3", {}, "Recommendations"), recommendationList(c.recommendations),
      h("h3", {}, "By host"), c.by_host.length ? table([
        { label: "Host", key: "host" }, { label: "Boards live", key: "boards_live", num: true, digits: 0 },
        { label: "Slots", render: (x) => x.slots_in_use + " / " + x.slots_total }, { label: "Free", key: "slots_free", num: true, digits: 0 },
        { label: "Packing", render: (x) => x.packing_efficiency === null || x.packing_efficiency === undefined ? "–" : (100 * x.packing_efficiency).toFixed(0) + " %" },
        { label: "Nodes", key: "nodes_live", num: true, digits: 0 }, { label: "Unmet", key: "demand_unmet", num: true, digits: 0 },
        { label: "Kernel demand", render: (x) => Object.entries(x.kernel_demand).map(([k, v]) => k + "×" + v).join(", ") || "–" },
      ], c.by_host, "By host") : h("p", { class: "muted" }, "No hosts reported yet (no heartbeats or demand reports)."),
      h("h3", {}, "PCB candidates"), c.pcb_candidates.length ? table([
        { label: "Circuit", render: (x) => h("a", { class: "row-link", href: "#/circuits/" + encodeURIComponent(x.circuit) + "/pcb" }, x.circuit) },
        { label: "Hz", key: "measured_hz", num: true, digits: 4 }, { label: "Layer", key: "layer", num: true, digits: 0 },
        { label: "Context", key: "context" }, { label: "Reward", key: "reward", num: true, digits: 3 },
        { label: "Reference", key: "reference", num: true, digits: 3 }, { label: "Improvement", key: "improvement", num: true, digits: 3 },
        { label: "BOM £", key: "bom_cost_gbp", num: true, digits: 2 },
      ], c.pcb_candidates, "PCB candidates") : h("p", { class: "muted" }, "None yet."),
      h("h3", {}, "Alternative circuits"), c.alternative_circuits.length ? table([
        { label: "Circuit", key: "circuit" }, { label: "Context", key: "context" }, { label: "Reward", key: "reward", num: true, digits: 3 },
        { label: "In use", key: "in_use" }, { label: "In-use reward", key: "in_use_reward", num: true, digits: 3 },
      ], c.alternative_circuits, "Alternatives") : h("p", { class: "muted" }, "None: the circuit in use is the best recorded for each context."),
      h("h3", {}, "Kernels without hardware"), table([{ label: "Kernel", key: "kernel" }, { label: "Wanted", key: "wanted", num: true, digits: 0 }, { label: "Source", key: "source" }, { label: "Reason", key: "reason" }], c.kernels_unavailable, "Kernels unavailable"),
      h("h3", {}, "Migration to hardware"), migrationTable(c.migration),
      h("h3", {}, "PCB bill-of-materials estimate per circuit"), table([{ label: "Circuit", key: "circuit" }, { label: "£ per board", key: "gbp", num: true, digits: 2 }], boms, "BOM cost"),
      c.notes.length ? h("ul", { class: "obs small" }, c.notes.map((n) => h("li", {}, n))) : null,
      h("details", {}, h("summary", {}, "Raw capacity JSON"), h("pre", { class: "code" }, JSON.stringify(c, null, 2))));
    live.refresh = true;
  }

  // ---------------------------------------------------------------- discovery
  function verdictBadge(v, label) {
    const cls = v === "biological" ? "pass" : v === "functional_only" ? "kind" : "fail";
    const text = v === "biological" ? "biological" : v === "functional_only" ? "functional only" : String(v || "–");
    return h("span", { class: "badge " + cls, title: label || "" }, text);
  }
  function reasonList(rs) {
    return rs && rs.length ? h("ul", { class: "obs small" }, rs.map((x) => h("li", {}, x))) : h("span", { class: "muted" }, "–");
  }
  function taskTable(rows, caption) {
    return rows.length ? table([
      { label: "Task", key: "id" }, { label: "Kernel", key: "kernel" }, { label: "Context", key: "context" },
      { label: "Device", key: "device" }, { label: "Seed", key: "seed", num: true, digits: 0 },
      { label: "State", render: (t) => h("span", { class: "badge kind" }, t.state) },
      { label: "Why", key: "reason" }, { label: "Source", key: "source" },
      { label: "Job", render: (t) => t.handle ? (t.provider || "") + " " + t.handle : "–" },
      { label: "Error", render: (t) => t.error || "–" },
    ], rows, caption) : h("p", { class: "muted" }, "None.");
  }
  async function decideApproval(id, decision) {
    try {
      await api("/discovery/approvals/" + encodeURIComponent(id), { method: "POST", json: { decision } });
      refresh(true);
    } catch (e) {
      const box = document.getElementById("approval-msg");
      if (box) fill(box, notice("Not recorded: " + (e instanceof HttpError ? e.status + ": " + e.message : String(e)), "bad"));
    }
  }
  // Interwoven merging: compatible circuits on one board, each selected by
  // the stimulus alone. Details at /api/ames/v1/discovery/interweave.
  function interweaveSection(iw) {
    if (!iw) return null;
    const pct = (x) => x === null || x === undefined ? "–" : fmt(x, 1) + " %";
    const counts = Object.entries(iw.verdicts || {}).filter(([, n]) => n > 0).map(([v, n]) => v.replace(/_/g, " ") + " " + n).join(", ");
    return h("div", {},
      h("h3", {}, "Interwoven boards"),
      kv([["Mode", iw.mode + (iw.mode === "run" && !iw.verifying ? " (no SPICE binary: proposals only)" : "")],
        ["Passes", String(iw.passes) + (iw.in_flight ? " · one running" : "")],
        ["Last / next pass", (iw.last_pass_unix_s ? when(iw.last_pass_unix_s) : "never") + " / " + (iw.next_pass_unix_s ? when(iw.next_pass_unix_s) : "–")],
        ["Decisions", counts || "none yet"], ["Combined records", String(iw.merged_total)]]),
      iw.recent && iw.recent.length ? table([
        { label: "When", render: (e) => when(e.unix_s) },
        { label: "Members", render: (e) => e.members.map((m) => fmt(m.f_pcb_hz, 2) + " Hz").join(" + ") },
        { label: "Verdict", render: (e) => h("span", { class: "badge " + (e.verdict === "merged" ? "pass" : e.verdict === "proposed" ? "kind" : "fail") }, e.verdict.replace(/_/g, " ")) },
        { label: "Area saved", render: (e) => pct(e.area_saved_pct) },
        { label: "Parts saved", render: (e) => pct(e.parts_saved_pct) },
        { label: "Worst crosstalk", render: (e) => e.worst_crosstalk === null || e.worst_crosstalk === undefined ? "–" : fmt(100 * e.worst_crosstalk, 2) + " %" },
        { label: "Why", key: "summary" },
      ], iw.recent, "Interweave evaluations") : h("p", { class: "muted" }, "No group evaluated yet."));
  }

  async function renderDiscovery(seq, target) {
    const [r, f, cal] = await Promise.all([api("/discovery"), api("/discovery/fronts?include=all"), api("/discovery/calibration")]);
    if (seq !== renderSeq) return;
    setStatus("auth-status", "Access ok", "ok");
    const d = r.body, fr = f.body, c = cal.body, g = d.gates || {}, cfg = d.config || {};
    const waiting = d.approvals.filter((a) => a.state === "awaiting_approval");
    fill(target,
      h("div", { class: "section-head" }, h("h2", { class: "section-title" }, "Discovery"), h("button", { class: "secondary", type: "button", onclick: () => refresh(true) }, "Refresh")),
      d.mode === "off" ? notice("Discovery is off (AMES_DISCOVERY=off). Set plan to prioritise and rank without submitting jobs, or run to submit them.", "warn") : null,
      d.registry_error ? notice("Kernel registry: " + d.registry_error, "bad") : null,
      h("div", { class: "cards" },
        card("Mode", d.mode, "provider " + cfg.provider + (cfg.allowed_nodes && cfg.allowed_nodes.length ? " · nodes " + cfg.allowed_nodes.join(", ") : "")),
        card("Gate", g.ok ? "open" : "closed", g.reason || "not checked yet"),
        card("Queued / running", d.queue.length + " / " + d.running.length, "cap " + cfg.max_concurrent + " at once, " + (g.jobs_today || 0) + " of " + cfg.max_jobs_per_day + " today"),
        card("Results", String(d.counts.results), "SIMULATED harness digests"),
        card("Waiting for a person", String(waiting.length), "hardware windows; AMES never runs hardware itself"),
        card("Adviser (Gail)", d.adviser.configured ? String(d.adviser.calls_today) + " today" : "off", d.adviser.configured ? "low priority, rate limited" : "no token configured")),
      h("h3", {}, "Capacity signal"), kv([["Signal", g.signal || "–"], ["Hosts under memory pressure", (g.pressure_hosts || []).join(", ") || "none"], ["Room", g.room ? g.room.reason : "–"], ["Other users' jobs waiting", g.room ? g.room.foreign_pending : "–"]]),
      h("h3", {}, "Priorities"), table([
        { label: "Kernel", key: "kernel" }, { label: "Tier", render: (p) => p.tier + " · " + p.tier_label },
        { label: "Wanted", key: "wanted", num: true, digits: 0 },
        { label: "Best", render: (p) => p.best_verdict ? verdictBadge(p.best_verdict) : h("span", { class: "muted" }, "none") },
        { label: "Per chip", render: (p) => p.best_per_chip === null || p.best_per_chip === undefined ? "–" : String(p.best_per_chip) },
        { label: "Left", render: (p) => p.work_left + " / " + p.work_total },
        { label: "Why", render: (p) => reasonList(p.reasons) },
      ], d.priorities, "Priorities"),
      d.without_harness.length ? h("p", { class: "muted small" }, "No harness yet: " + d.without_harness.map((k) => k.kernel + (k.wanted ? " (wanted " + k.wanted + ")" : "")).join(", ")) : null,
      h("h3", {}, "Hardware windows"), h("div", { id: "approval-msg" }),
      d.approvals.length ? h("div", {}, d.approvals.map((a) => h("details", { class: "approval", open: a.state === "awaiting_approval" ? "" : null },
        h("summary", {}, a.id + " · " + a.kernel + " · " + a.candidate + " · ", h("span", { class: "badge " + (a.state === "approved" ? "pass" : a.state === "rejected" ? "fail" : "kind") }, a.state)),
        kv([["Context", a.context], ["Device model", a.device], ["Result", a.result_id], ["Board", a.board || "none live now"], ["Consumers on it now", a.board_consumers],
          ["Window", "at most " + a.window_max_min + " min"], ["Conductor", a.conductor.state + (a.conductor.work_item ? " " + a.conductor.work_item : "") + (a.conductor.error ? " (" + a.conductor.error + ")" : "")],
          ["Decided", a.decided_by ? a.decided_by + " " + when(a.decided_unix_s) + (a.note ? " · " + a.note : "") : "–"]]),
        h("h4", {}, "Plan"), h("ol", { class: "small" }, a.plan.map((x) => h("li", {}, x))),
        h("h4", {}, "Pi.Ka safety rules"), h("ul", { class: "obs small" }, a.safety.map((x) => h("li", {}, x))),
        a.state === "awaiting_approval" ? h("div", { class: "actions" },
          h("button", { type: "button", onclick: () => decideApproval(a.id, "approve") }, "Approve (needs ames:control)"),
          h("button", { class: "secondary", type: "button", onclick: () => decideApproval(a.id, "reject") }, "Reject")) : null))) : h("p", { class: "muted" }, "None asked yet."),
      h("h3", {}, "Promotions"), d.promotions.length ? table([
        { label: "When", render: (p) => when(p.unix_s) }, { label: "Kernel", key: "kernel" }, { label: "Context", key: "context" }, { label: "Device", key: "device" },
        { label: "Design", key: "candidate" }, { label: "Verdict", render: (p) => verdictBadge(p.verdict, p.verdict_label) },
        { label: "Worst ratio", key: "worst_ratio", num: true, digits: 3 }, { label: "Per chip", key: "per_chip", num: true, digits: 0 },
        { label: "Replaces", render: (p) => p.previous || "–" }, { label: "Next", key: "state" }, { label: "Why", key: "detail" },
      ], d.promotions, "Promotions") : h("p", { class: "muted" }, "None yet."),
      interweaveSection(d.interweave),
      h("h3", {}, "Queue"), taskTable(d.queue, "Queued"),
      h("h3", {}, "Running"), taskTable(d.running, "Running"),
      h("h3", {}, "Pareto fronts"), h("p", { class: "muted small" }, fr.rule),
      fr.groups.length ? h("div", {}, fr.groups.map((grp) => h("details", {},
        h("summary", {}, grp.kernel + " · " + grp.context + " · " + grp.device + " · " + grp.biological + " biological, " + grp.functional_only + " functional only, " + grp.candidates + " candidates"),
        table([
          { label: "Rank", key: "rank", num: true, digits: 0 }, { label: "Design", render: (x) => x.candidate.name },
          { label: "Verdict", render: (x) => verdictBadge(x.verdict, x.verdict_label) },
          { label: "Functional", render: (x) => x.candidate.functional_pass + "/" + x.candidate.devices },
          { label: "Biological", render: (x) => x.candidate.biological_pass + "/" + x.candidate.devices },
          { label: "Worst ratio", render: (x) => fmt(x.candidate.worst_ratio_max, 3) },
          { label: "Per chip", render: (x) => String(x.candidate.per_chip) },
          { label: "Host IO", render: (x) => x.candidate.host_writes_per_step + "w " + x.candidate.host_reads_per_step + "r" },
          { label: "Real time on Pi.Ka", render: (x) => x.host_budget ? (x.host_budget.instances_real_time + " inst" + (x.host_budget.speed_max == null ? "" : ", max " + fmt(x.host_budget.speed_max, 3) + "x")) : "–" },
          { label: "Front", render: (x) => (x.biological_front ? "biological " : "") + (x.functional_front ? "functional" : "") || "–" },
          { label: "Working for", render: (x) => workingBadges(x.working_for) },
          { label: "Seed", key: "seed", num: true, digits: 0 },
        ], grp.ranked, "Ranked candidates")))) : h("p", { class: "muted" }, "No results yet."),
      h("h3", {}, "Decisions"), d.decisions.length ? table([
        { label: "When", render: (x) => when(x.unix_s) }, { label: "Kind", render: (x) => h("span", { class: "badge kind" }, x.kind) },
        { label: "Kernel", render: (x) => x.kernel || "–" }, { label: "What", key: "summary" }, { label: "Why", render: (x) => reasonList(x.reasons) },
      ], d.decisions.slice(0, 60), "Decisions") : h("p", { class: "muted" }, "None yet."),
      h("h3", {}, "Device-model calibration"), h("p", { class: "muted small" }, c.note),
      c.groups.length ? table([
        { label: "Board", key: "board" }, { label: "Chip", key: "chip", num: true, digits: 0 },
        { label: "CAB clock Hz", render: (x) => x.f_cab_hz === null ? "–" : fmt(x.f_cab_hz, 4) },
        { label: "Records", key: "n", num: true, digits: 0 }, { label: "Measured / predicted", key: "mean_ratio", num: true, digits: 4 },
        { label: "Spread", key: "sd_ratio", num: true, digits: 4 }, { label: "Last", key: "last_ratio", num: true, digits: 4 },
        { label: "Drift / day", render: (x) => x.drift_per_day === null ? "–" : signed(100 * x.drift_per_day, 3) + " %" },
        { label: "Flags", render: (x) => x.flags.length ? x.flags.join("; ") : "–" },
      ], c.groups, "Calibration") : h("p", { class: "muted" }, "No hardware records with a prediction yet."),
      h("h3", {}, "Adviser notes"), h("p", { class: "muted small" }, "LLM commentary from Gail: hypotheses to simulate, never evidence."),
      d.adviser.notes.length ? h("div", {}, d.adviser.notes.map((n) => h("details", {},
        h("summary", {}, when(n.unix_s) + " · " + n.kernel + " · " + n.outcome + " · " + n.detail),
        kv([["Model", n.model || "–"], ["Critique", n.critique || "–"], ["Explanation", n.explanation || "–"], ["Refused", n.refused.join("; ") || "–"]]),
        n.proposals.length ? h("ul", { class: "obs small" }, n.proposals.map((p) => h("li", {}, JSON.stringify(p.params) + ": " + p.hypothesis))) : null))) : h("p", { class: "muted" }, d.adviser.configured ? "No consultations yet." : "The adviser is off."),
      h("details", {}, h("summary", {}, "Raw discovery JSON"), h("pre", { class: "code" }, JSON.stringify(d, null, 2))));
    live.refresh = true;
  }

  // ---------------------------------------------------------------- storage
  function bytes(n) {
    if (n === null || n === undefined) return "–";
    const u = ["B", "KiB", "MiB", "GiB", "TiB"];
    let i = 0, v = n;
    while (v >= 1024 && i < u.length - 1) { v /= 1024; i += 1; }
    return (i ? v.toFixed(1) : String(v)) + " " + u[i];
  }

  async function renderStorage(seq, target) {
    const r = await api("/storage");
    if (seq !== renderSeq) return;
    setStatus("auth-status", "Access ok", "ok");
    const s = r.body, cfg = s.config, last = s.last;
    if (!s.ready || !last) {
      fill(target, h("h2", { class: "section-title" }, "Storage"), pendingNote("The first storage pass has not run yet."));
      live.refresh = true;
      return;
    }
    const a = last.accounting, p = last.pressure_after || last.pressure_before;
    const usage = (m) => Object.entries(m).map(([k, v]) => ({ name: k, bytes: v.bytes, files: v.files })).sort((x, y) => y.bytes - x.bytes);
    fill(target,
      h("div", { class: "section-head" }, h("h2", { class: "section-title" }, "Storage"), h("button", { class: "secondary", type: "button", onclick: () => refresh(true) }, "Refresh")),
      p && p.tight ? notice("Storage pressure is tight: " + p.reasons.join("; ") + ". The least useful circuits are pruned, heavy artefacts first.", "bad") : null,
      cfg.prune !== "on" ? notice("Pruning is " + cfg.prune + " (AMES_STORAGE_PRUNE).", "warn") : null,
      h("div", { class: "cards" },
        card("AMES owns", bytes(a.owned_bytes), a.truncated ? "walk stopped at its file cap" : "store, discovery runs, state"),
        card("Pressure", p ? (p.tight ? "tight" : "ok") : "–", "tight below " + cfg.tight_free_pct + " % free" + (cfg.quota_bytes ? " or over " + bytes(cfg.quota_bytes) : "") + "; prune to " + cfg.target_free_pct + " %"),
        card("Pruning", s.episode ? "under way" : "idle", "never without tight pressure"),
        card("Pruned since start", bytes(Object.values(s.pruned_bytes_total).reduce((x, y) => x + y, 0)), Object.entries(s.prune_actions_total).map(([k, v]) => v + " " + k).join(", ") || "nothing"),
        card("Last pass", when(last.unix_s), s.passes + " passes, every " + cfg.interval_s + " s")),
      h("p", { class: "muted small" }, s.policy),
      h("h3", {}, "Filesystems"), p ? table([
        { label: "Area", key: "area" }, { label: "Path", render: (f) => h("span", { class: "mono small" }, f.path) },
        { label: "Size", render: (f) => f.stat ? bytes(f.stat.total_bytes) : "–" },
        { label: "Free", render: (f) => f.stat ? bytes(f.stat.avail_bytes) : "–" },
        { label: "Free %", render: (f) => f.free_pct === null ? "–" : fmt(f.free_pct, 1) },
        { label: "State", render: (f) => h("span", { class: "badge " + (f.tight ? "fail" : "pass") }, f.tight ? "tight" : "ok") },
      ], p.filesystems, "Filesystems") : null,
      h("div", { class: "detail-grid" },
        h("div", { class: "block" }, h("h3", {}, "By category"), table([{ label: "Category", key: "name" }, { label: "Bytes", render: (x) => bytes(x.bytes) }, { label: "Files", key: "files", num: true, digits: 0 }], usage(a.by_category), "By category")),
        h("div", { class: "block" }, h("h3", {}, "By kind"), table([{ label: "Kind", key: "name" }, { label: "Bytes", render: (x) => bytes(x.bytes) }, { label: "Files", key: "files", num: true, digits: 0 }], usage(a.by_kind), "By kind")),
        h("div", { class: "block" }, h("h3", {}, "By kernel"), table([{ label: "Kernel", key: "name" }, { label: "Bytes", render: (x) => bytes(x.bytes) }, { label: "Files", key: "files", num: true, digits: 0 }], usage(a.by_kernel), "By kernel")),
        h("div", { class: "block" }, h("h3", {}, "Protected in the last pass"), kv(Object.entries(last.protected).map(([k, v]) => [k.replace("_", " "), v])))),
      h("h3", {}, "Pruning audit"), s.recent_actions.length ? table([
        { label: "When", render: (x) => when(x.unix_s) }, { label: "Action", render: (x) => h("span", { class: "badge " + (x.dry_run ? "kind" : "stale") }, x.action) },
        { label: "Circuit", render: (x) => h("span", { class: "mono small" }, x.unit) }, { label: "Kernel", key: "kernel" },
        { label: "Kind", key: "kind" }, { label: "Bytes", render: (x) => bytes(x.bytes) },
        { label: "Usefulness", key: "usefulness", num: true, digits: 3 }, { label: "Why", key: "why" },
      ], s.recent_actions, "Pruning audit") : h("p", { class: "muted" }, "Nothing pruned."),
      h("details", {}, h("summary", {}, "Accounting by area, kind and kernel"), table([
        { label: "Area", key: "area" }, { label: "Kind", key: "kind" }, { label: "Category", key: "category" }, { label: "Kernel", key: "kernel" },
        { label: "Bytes", render: (x) => bytes(x.bytes) }, { label: "Files", key: "files", num: true, digits: 0 },
      ], a.entries, "Accounting")));
    live.refresh = true;
  }

  // ---------------------------------------------------------------- live feed
  function connect() {
    if (token || typeof EventSource === "undefined") {
      refreshState.feed = "Polling every 30 s (token mode)";
      setStatus("live-status", refreshState.feed, "warn");
      setInterval(() => scheduleRefresh(0), 30000);
      return;
    }
    const es = new EventSource(API + "/events", { withCredentials: true });
    es.addEventListener("hello", () => { refreshState.feed = "Live"; setStatus("live-status", "Live feed connected", "ok"); });
    es.addEventListener("circuit", () => { if (route.view === "circuits" || route.view === "capacity") scheduleRefresh(); });
    es.addEventListener("experiment", () => { if (route.view === "experiments") scheduleRefresh(); });
    es.addEventListener("fleet", () => { if (route.view === "fleet" || route.view === "capacity") scheduleRefresh(); });
    es.addEventListener("discovery", () => { if (route.view === "discovery" || route.view === "circuits") scheduleRefresh(); });
    es.addEventListener("storage", () => { if (route.view === "storage" || route.view === "circuits") scheduleRefresh(); });
    es.addEventListener("job", (ev) => {
      try {
        const d = JSON.parse(ev.data);
        if (d.circuit === live.circuit && live.onJob && (d.status === "ready" || d.status === "failed")) live.onJob();
      } catch (_) { /* ignore malformed events */ }
    });
    es.onerror = () => { refreshState.feed = "Live feed reconnecting"; setStatus("live-status", "Live feed reconnecting", "warn"); };
  }

  // ---------------------------------------------------------------- start
  const tokenInput = document.getElementById("token");
  tokenInput.value = token;
  document.getElementById("save-token").addEventListener("click", () => {
    token = tokenInput.value.trim();
    try { if (token) sessionStorage.setItem("ames-token", token); else sessionStorage.removeItem("ames-token"); } catch (_) { /* storage unavailable */ }
    render();
  });
  document.getElementById("clear-token").addEventListener("click", () => {
    token = "";
    tokenInput.value = "";
    try { sessionStorage.removeItem("ames-token"); } catch (_) { /* storage unavailable */ }
    render();
  });
  window.addEventListener("hashchange", () => { render(); });
  connect();
  render();
})();
