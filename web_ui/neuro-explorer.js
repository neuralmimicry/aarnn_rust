// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//
// Neuro Explorer (web): model library, circuit analytics, morphology viewer
// and single-neuron simulation over /api/neuro/*. All work runs on the
// server off the request and simulation threads; this page only renders.
// Forms are generic: they are drawn from the schema the server sends
// (group, group_order, ui_element), so a chat assistant's proposal edits
// the same form, shown as a diff the user accepts or rejects.
(function () {
  "use strict";

  var SERIES = ["#338ced", "#e76624", "#00a888", "#d28e05", "#e24d8b", "#0aac23", "#9887ef", "#eb6263"];
  var SEQ = ["#0e3d7e", "#1757ac", "#2370cd", "#338ced", "#6aabf1", "#9dc8f7", "#cce3fd"];
  var SIZ = "#fbb315";
  var INK = "#f2efeb";
  var MUTED = "#d8d2ca";
  var GRID = "rgba(255,255,255,0.10)";
  var EMPTY = "#222222";
  var SECTION = {
    2: [SERIES[0], "axon"],
    3: [SERIES[1], "basal dendrite"],
    4: [SERIES[2], "apical dendrite"]
  };
  var TABS = [
    ["library", "Model library"],
    ["analytics", "Circuit analytics"],
    ["morphology", "Morphology viewer"],
    ["single", "Single-neuron simulation"],
    ["channels", "Ion channels"],
    ["campaigns", "Campaigns"]
  ];

  var st = {
    built: false,
    tab: "library",
    lib: {
      entries: [],
      facets: null,
      total: 0,
      root: "",
      filter: { text: "", kind: "", species: "", region: "", cell_type: "", topology: "" },
      selected: null
    },
    embody: null,
    an: { source: "workspace", path: "", grouping: "population", metric: "probability", result: null, drill: null, request: null },
    morph: { a: null, b: null, rows: null, yaw: 0.6, pitch: 0.3, zoom: 1, species: "", drag: null },
    sn: {
      schema: null,
      values: null,
      maxCoordinates: 32,
      cell: { kind: "canonical", "class": "unipolar" },
      cellLabel: "canonical unipolar",
      model: "izh",
      preset: "RS",
      species: "",
      runs: null,
      coord: 0,
      sweep: -1,
      proposal: null,
      busy: false,
      placement: null
    },
    // Phase 2: SONATA conversion, ion channels, campaigns, atlas, launch.
    jobs: {},
    son: { ladder: null, bodies: null, path: null, auto: true, depth: 1, morph: 0, nodeSet: "", maxCells: 0, morphologies: true, body: "", species: "",
      converted: null, pops: null, stats: [], columns: "syn_weight, delay", cells: null },
    ch: { source: null, report: null, model: null, filter: "" },
    camp: { schema: null, values: null, proposal: null, proposalError: null, maxCoordinates: 256, metrics: [], result: null, x: 0, by: -1, metric: "mean_frequency_hz" },
    atlas: { tree: null, ids: null, node: null, loading: false },
    sessions: []
  };

  // ------------------------------------------------------------ helpers

  function el(tag, attrs, children) {
    var node = document.createElement(tag);
    var a = attrs || {};
    Object.keys(a).forEach(function (k) {
      var v = a[k];
      if (v === null || v === undefined || v === false) return;
      if (k === "text") node.textContent = String(v);
      else if (k === "class") node.className = v;
      else if (k.indexOf("on") === 0 && typeof v === "function") node.addEventListener(k.slice(2), v);
      else if (k === "value") node.value = v;
      else if (v === true) node.setAttribute(k, "");
      else node.setAttribute(k, String(v));
    });
    (children || []).forEach(function (c) {
      if (c === null || c === undefined) return;
      node.appendChild(typeof c === "string" ? document.createTextNode(c) : c);
    });
    return node;
  }

  function clear(node) {
    while (node && node.firstChild) node.removeChild(node.firstChild);
    return node;
  }

  function fmt(x, digits) {
    if (x === null || x === undefined || typeof x !== "number" || !isFinite(x)) return "–";
    var d = digits === undefined ? 3 : digits;
    var ax = Math.abs(x);
    if (ax !== 0 && (ax >= 1e5 || ax < 1e-3)) return x.toExponential(2);
    return String(Number(x.toPrecision(Math.max(1, d + 1))));
  }

  function select(options, value, onchange, label) {
    var s = el("select", { class: "ne-select", "aria-label": label || null, onchange: function () { onchange(s.value); } });
    options.forEach(function (o) {
      var opt = el("option", { value: o[0], text: o[1] });
      if (String(o[0]) === String(value)) opt.selected = true;
      s.appendChild(opt);
    });
    return s;
  }

  function status(msg, isError) {
    var bar = document.getElementById("ne-status");
    if (!bar) return;
    bar.textContent = msg || "";
    bar.className = "ne-status" + (isError ? " error" : "");
  }

  function api(path, body) {
    var opts = body === undefined
      ? { method: "GET", credentials: "same-origin" }
      : { method: "POST", credentials: "same-origin", headers: { "content-type": "application/json" }, body: JSON.stringify(body) };
    var f = typeof window.runtimeFetch === "function" ? window.runtimeFetch : function (p, o) { return fetch(p, o); };
    return Promise.resolve(f(path, opts)).then(function (res) {
      return res.text().then(function (text) {
        var data = null;
        try { data = text ? JSON.parse(text) : null; } catch (e) { data = null; }
        if (!res.ok) throw new Error(data && data.error ? data.error : res.status + " " + res.statusText);
        return data;
      });
    });
  }

  function busy(promise, label) {
    status(label + "…");
    return promise.then(function (v) { status(""); return v; }, function (e) { status(label + ": " + e.message, true); throw e; });
  }

  function workspaceSource() {
    try {
      if (typeof window.activeSource !== "function") return null;
      var s = window.activeSource();
      if (s && s.kind === "workspace" && s.workspace) {
        var w = s.workspace;
        return { kind: "workspace", workspace_id: String(w.workspace_id || w.id || ""), owner: w.owner_id || null };
      }
    } catch (e) { /* no workspace selected */ }
    return null;
  }

  function seqColour(t) {
    var x = Math.max(0, Math.min(1, t)) * (SEQ.length - 1);
    var i = Math.min(SEQ.length - 2, Math.floor(x));
    return mix(SEQ[i], SEQ[i + 1], x - i);
  }

  function mix(a, b, t) {
    var pa = parseInt(a.slice(1), 16), pb = parseInt(b.slice(1), 16);
    var c = [16, 8, 0].map(function (s) {
      var x = (pa >> s) & 255, y = (pb >> s) & 255;
      return Math.round(x + (y - x) * t);
    });
    return "rgb(" + c.join(",") + ")";
  }

  function canvas(w, h) {
    var c = el("canvas", { class: "ne-canvas" });
    var r = window.devicePixelRatio || 1;
    c.width = Math.round(w * r);
    c.height = Math.round(h * r);
    c.style.width = w + "px";
    c.style.height = h + "px";
    var ctx = c.getContext("2d");
    ctx.scale(r, r);
    return { node: c, ctx: ctx, w: w, h: h };
  }

  function tooltip() {
    var t = document.getElementById("ne-tooltip");
    if (!t) {
      t = el("div", { id: "ne-tooltip", class: "ne-tooltip", hidden: true });
      document.body.appendChild(t);
    }
    return t;
  }

  function showTip(ev, lines) {
    var t = tooltip();
    clear(t);
    lines.forEach(function (l) { t.appendChild(el("div", { text: l })); });
    t.hidden = false;
    t.style.left = (ev.clientX + 14) + "px";
    t.style.top = (ev.clientY + 12) + "px";
  }

  function hideTip() { tooltip().hidden = true; }

  function table(head, rows) {
    var t = el("table", { class: "ne-table" });
    t.appendChild(el("thead", {}, [el("tr", {}, head.map(function (h) { return el("th", { text: h }); }))]));
    var body = el("tbody");
    rows.forEach(function (r) {
      body.appendChild(el("tr", {}, r.map(function (c) {
        return c instanceof Node ? el("td", {}, [c]) : el("td", { text: c === null || c === undefined ? "–" : String(c) });
      })));
    });
    t.appendChild(body);
    return t;
  }

  function topCounts(map, n) {
    return Object.keys(map || {}).map(function (k) { return [k, map[k]]; })
      .sort(function (a, b) { return b[1] - a[1]; }).slice(0, n || 8)
      .map(function (p) { return p[0] + " (" + p[1] + ")"; }).join(", ");
  }

  // A bar histogram on a canvas, with a hover tooltip per bin.
  function histogram(h, title, unit) {
    var box = el("div", { class: "ne-chart" }, [el("div", { class: "ne-chart-title", text: title })]);
    if (!h || !h.counts || !h.counts.length) {
      box.appendChild(el("div", { class: "ne-hint", text: "no data" }));
      return box;
    }
    var c = canvas(300, 130);
    var pad = { l: 34, r: 6, t: 6, b: 20 };
    var max = Math.max.apply(null, h.counts.concat([1]));
    var n = h.counts.length;
    var bw = (c.w - pad.l - pad.r) / n;
    var ctx = c.ctx;
    ctx.strokeStyle = GRID;
    ctx.beginPath();
    ctx.moveTo(pad.l, c.h - pad.b + 0.5);
    ctx.lineTo(c.w - pad.r, c.h - pad.b + 0.5);
    ctx.stroke();
    ctx.fillStyle = SERIES[0];
    h.counts.forEach(function (v, i) {
      var bh = (c.h - pad.t - pad.b) * v / max;
      var x = pad.l + i * bw + 1;
      ctx.fillRect(x, c.h - pad.b - bh, Math.max(1, bw - 2), bh);
    });
    ctx.fillStyle = MUTED;
    ctx.font = "10px sans-serif";
    ctx.fillText(fmt(h.lo, 2), pad.l, c.h - 6);
    var hiText = fmt(h.hi, 2);
    ctx.fillText(hiText, c.w - pad.r - ctx.measureText(hiText).width, c.h - 6);
    ctx.fillText(String(max), 2, pad.t + 8);
    c.node.addEventListener("mousemove", function (ev) {
      var rect = c.node.getBoundingClientRect();
      var i = Math.floor((ev.clientX - rect.left - pad.l) / bw);
      if (i < 0 || i >= n) { hideTip(); return; }
      var w = (h.hi - h.lo) / n;
      showTip(ev, [fmt(h.lo + i * w, 3) + " – " + fmt(h.lo + (i + 1) * w, 3) + (unit ? " " + unit : ""), h.counts[i] + " of " + h.total]);
    });
    c.node.addEventListener("mouseleave", hideTip);
    box.appendChild(c.node);
    box.appendChild(el("div", { class: "ne-hint", text: "mean " + fmt(h.mean, 3) + (unit ? " " + unit : "") + " · n " + h.total }));
    return box;
  }

  // ------------------------------------------------------------ shell

  function build() {
    var root = document.getElementById("neuro-surface");
    if (!root || st.built) return root;
    st.built = true;
    clear(root);
    var nav = el("nav", { class: "ne-tabs", "aria-label": "Neuro Explorer" });
    TABS.forEach(function (t) {
      nav.appendChild(el("button", {
        class: "surface-tab ne-tab" + (t[0] === st.tab ? " active" : ""),
        type: "button",
        "data-ne-tab": t[0],
        text: t[1],
        onclick: function () { setTab(t[0]); }
      }));
    });
    root.appendChild(el("div", { class: "placement-header" }, [
      el("div", {}, [
        el("div", { class: "panel-title", text: "Neuro Explorer" }),
        el("div", { class: "panel-hint", text: "Browse local models, analyse circuits, inspect morphology and simulate single neurons. Everything runs on this server; the live networks keep running." })
      ])
    ]));
    root.appendChild(nav);
    root.appendChild(el("div", { id: "ne-status", class: "ne-status", role: "status" }));
    root.appendChild(el("div", { id: "ne-coview", class: "ne-coview" }));
    root.appendChild(el("div", { id: "ne-body", class: "ne-body" }));
    return root;
  }

  function setTab(name) {
    st.tab = name;
    var nav = document.querySelectorAll("[data-ne-tab]");
    Array.prototype.forEach.call(nav, function (b) { b.classList.toggle("active", b.getAttribute("data-ne-tab") === name); });
    render();
  }

  function render() {
    var body = clear(document.getElementById("ne-body"));
    if (!body) return;
    renderEmbody(body);
    if (st.tab === "library") renderLibrary(body);
    else if (st.tab === "analytics") renderAnalytics(body);
    else if (st.tab === "morphology") renderMorphology(body);
    else if (st.tab === "channels") renderChannels(body);
    else if (st.tab === "campaigns") renderCampaigns(body);
    else renderSingle(body);
  }

  // ------------------------------------------------------------ embody

  // Put a network in a body: pick a body from the embodiment registry and
  // an engine (Webots, MuJoCo, Unreal, Unity, Isaac, the real hexapod). The
  // binding check matches channels by name and shows where each comes from.
  function openEmbody(name, source, preferBody) {
    st.embody = { name: name, source: source || null, bodies: null, body: null, engine: "mujoco", check: null, checking: false, form: null, launching: false };
    render();
    busy(api("/api/neuro/embodiments"), "Reading the embodiment registry").then(function (d) {
      if (!st.embody) return;
      st.embody.bodies = d.bodies || [];
      var pref = st.embody.bodies.filter(function (r) { return r.body.id === preferBody; })[0];
      if (pref) st.embody.body = pref.body.id;
      else if (st.embody.bodies.length) st.embody.body = st.embody.bodies[0].body.id;
      runBindingCheck();
    }).catch(function () {});
  }

  function runBindingCheck() {
    var e = st.embody;
    if (!e || !e.body) return;
    var req = { source: e.source, network: e.name, body: e.body, engine: e.engine };
    e.checking = true;
    e.check = null;
    render();
    busy(api("/api/neuro/embody/check", req), "Checking the binding").then(function (c) {
      if (st.embody === e && c.body === e.body && c.engine === e.engine) e.check = c;
    }).catch(function () {}).then(function () { e.checking = false; if (st.embody === e) render(); });
  }

  function embodyButton(name, source) {
    return el("button", { class: "btn small", type: "button", text: "Embody…", title: "Put this network in a body",
      onclick: function () { openEmbody(name, source); } });
  }

  var SOURCE_COLOUR = { real: SERIES[2], estimated: SIZ, unavailable: SERIES[7] };
  var MATCH_TEXT = { label: "label", position: "position (unverified)", unmatched_body: "body unbound", unmatched_network: "network unmatched" };

  function renderEmbody(body) {
    var e = st.embody;
    if (!e) return;
    var box = el("div", { class: "ne-proposal ne-embody" }, [
      el("div", { class: "fpv-toolbar" }, [
        el("strong", { text: "Embody: " + e.name }),
        el("button", { class: "btn ghost small", type: "button", text: "Close", onclick: function () { st.embody = null; render(); } })
      ]),
      el("div", { class: "ne-hint", text: "The network's sensory cells take the body's sensors and its output cells drive the body's motors. Channels are bound by name." })
    ]);
    if (!e.bodies) { box.appendChild(el("div", { class: "ne-hint", text: "Reading the embodiment registry…" })); body.appendChild(box); return; }
    if (!e.bodies.length) { box.appendChild(el("div", { class: "ne-hint", text: "No embodiment registry on this server." })); body.appendChild(box); return; }
    var chosen = e.bodies.filter(function (r) { return r.body.id === e.body; })[0] || e.bodies[0];
    var engines = chosen.body.engines;
    if (!engines.some(function (o) { return o.engine === e.engine; })) e.engine = "mujoco";
    box.appendChild(el("div", { class: "fpv-toolbar" }, [
      select(e.bodies.map(function (r) {
        var b = r.body;
        return [b.id, b.id + " · " + b.sensory + " sensors / " + b.output + " motors" + (b.legacy ? " · trained profile" : "")];
      }), chosen.body.id, function (v) { e.body = v; runBindingCheck(); }, "body"),
      select(engines.map(function (o) { return [o.engine, o.title]; }), e.engine, function (v) { e.engine = v; runBindingCheck(); }, "engine")
    ]));
    if (!e.source) box.appendChild(el("div", { class: "ne-hint", text: "Inputs and outputs are chosen when the circuit is imported; showing the body's channels and where each comes from." }));
    var c = e.check;
    if (e.checking && !c) box.appendChild(el("div", { class: "ne-hint", text: "Checking the binding…" }));
    if (c) {
      box.appendChild(el("div", { class: "ne-status" + (c.bindable ? "" : " warn"), text: c.summary }));
      (c.problems || []).forEach(function (p) { box.appendChild(el("div", { class: "ne-status error", text: "• " + p })); });
      box.appendChild(table(["Check", "Result"], [
        ["Clock", c.clock_note],
        ["Digests", "model " + String(c.model_digest).slice(0, 12) + " · IO " + String(c.io_digest).slice(0, 12) + " · " + c.digest_note],
        ["Controller transfer", c.controller_transfer || "not recorded"],
        ["Acceptance (this engine)", c.acceptance || "not in the acceptance matrix"],
        ["Portability", c.portability]
      ].concat(c.cell_binding ? cellBindingRows(c.cell_binding) : [])));
      var cov = function (name, v) { return [name, v.matched, v.positional, v.unmatched_body, v.unmatched_network, v.real, v.estimated, v.unavailable]; };
      box.appendChild(table(["", "matched", "by position", "body unbound", "network unmatched", "real", "estimated", "unavailable"],
        [cov("Sensors", c.sensor_coverage), cov("Motors", c.motor_coverage)]));
      var rows = c.sensors.concat(c.motors).map(function (ch) {
        var src = el("span", { text: ch.source, style: "color:" + (SOURCE_COLOUR[ch.source] || INK) });
        return [ch.body || "–", ch.network || "–", ch.kind, MATCH_TEXT[ch.matched] || ch.matched, src, ch.note];
      });
      box.appendChild(el("details", {}, [el("summary", { text: "Channels (" + rows.length + ")" }), table(["Body channel", "Network cell", "Kind", "Binding", "Source", "Note"], rows)]));
    }
    box.appendChild(el("details", {}, [el("summary", { text: "Engines for this body" }),
      table(["Engine", "Asset", "Acceptance", "Notes", "Today's launcher (body's own network)"], engines.map(function (o) {
        return [(o.available ? "● " : "○ ") + o.title, o.asset || "–", (o.acceptance || "not in matrix") + "; portability " + o.portability, o.note,
          o.available && o.launcher ? el("code", { text: o.launcher }) : "–"];
      }))]));
    renderLaunch(box, e, c);
    body.appendChild(box);
  }

  // ------------------------------------------------------------ library

  function loadLibrary(rescan) {
    var f = st.lib.filter;
    var q = Object.keys(f).filter(function (k) { return f[k]; })
      .map(function (k) { return encodeURIComponent(k) + "=" + encodeURIComponent(f[k]); }).join("&");
    var p = rescan ? api("/api/neuro/library/scan", {}) : api("/api/neuro/library" + (q ? "?" + q : ""));
    return busy(p, rescan ? "Scanning the library" : "Loading the library").then(function (d) {
      st.lib.entries = d.entries || [];
      st.lib.facets = d.facets || null;
      st.lib.total = d.total || 0;
      st.lib.root = d.root || "";
      if (rescan) { st.atlas.tree = null; st.atlas.ids = null; st.atlas.node = null; }
      if (rescan && q) return loadLibrary(false);
      if (st.tab === "library") render();
    });
  }

  function facetSelect(key, label, facetKey) {
    var counts = (st.lib.facets && st.lib.facets[facetKey]) || {};
    var opts = [["", "Any " + label]].concat(Object.keys(counts).map(function (k) { return [k, k + " (" + counts[k] + ")"]; }));
    return select(opts, st.lib.filter[key], function (v) { st.lib.filter[key] = v; loadLibrary(false); }, label);
  }

  function renderLibrary(body) {
    var text = el("input", { class: "ne-input", type: "search", placeholder: "Search names, types, regions", value: st.lib.filter.text });
    text.addEventListener("change", function () { st.lib.filter.text = text.value; loadLibrary(false); });
    var upload = el("input", { type: "file", accept: ".swc,.asc,.mod,.json", class: "ne-file" });
    upload.addEventListener("change", function () {
      var file = upload.files && upload.files[0];
      if (!file) return;
      file.text().then(function (content) {
        return busy(api("/api/neuro/library/upload", { name: file.name, content: content }), "Uploading " + file.name);
      }).then(function () { return loadLibrary(false); }).catch(function () { /* status shown */ });
    });
    body.appendChild(el("div", { class: "fpv-toolbar" }, [
      text,
      facetSelect("kind", "kind", "kinds"),
      facetSelect("species", "species", "species"),
      facetSelect("region", "region", "regions"),
      facetSelect("cell_type", "cell type", "cell_types"),
      facetSelect("topology", "topology", "topology"),
      el("button", { class: "btn small", type: "button", text: "Rescan", onclick: function () { loadLibrary(true).catch(function () {}); } }),
      el("label", { class: "ne-upload" }, ["Add file ", upload])
    ]));
    body.appendChild(el("div", { class: "ne-hint", text: (st.lib.root ? "Library: " + st.lib.root + " · " : "") + st.lib.entries.length + " shown of " + st.lib.total }));
    var cols = el("div", { class: "ne-split" });
    var list = el("div", { class: "ne-list" });
    list.appendChild(atlasPanel());
    st.lib.entries.filter(function (e) { return !st.atlas.ids || st.atlas.ids.indexOf(e.id) >= 0; }).forEach(function (e) {
      var row = el("button", {
        type: "button",
        class: "ne-list-item" + (st.lib.selected === e.id ? " active" : ""),
        onclick: function () { st.lib.selected = e.id; render(); }
      }, [
        el("div", { class: "ne-list-name", text: e.name }),
        el("div", { class: "ne-hint", text: [e.kind || "unknown", e.species || "", e.neurons ? e.neurons + " cells" : "", e.licence || ""].filter(Boolean).join(" · ") })
      ]);
      list.appendChild(row);
    });
    if (!st.lib.entries.length) list.appendChild(el("div", { class: "ne-hint", text: "Nothing here yet. Put SONATA circuits, AARNN snapshots, SWC/ASC morphologies, NMODL files or NWB recordings in the library folder, then Rescan." }));
    cols.appendChild(list);
    var sel = st.lib.entries.filter(function (e) { return e.id === st.lib.selected; })[0];
    cols.appendChild(sel ? libraryDetail(sel) : el("div", { class: "ne-detail ne-hint", text: "Select an entry to see its provenance and licence." }));
    body.appendChild(cols);
  }

  function libraryDetail(e) {
    var d = el("div", { class: "ne-detail" });
    d.appendChild(el("h3", { text: e.name }));
    var rows = [
      ["Kind", e.kind || "unknown"],
      ["Species", e.species || "–"],
      ["Cells", e.neurons === null || e.neurons === undefined ? "–" : e.neurons],
      ["Connections", e.connections === null || e.connections === undefined ? "–" : e.connections],
      ["Regions", topCounts(e.regions) || "–"],
      ["Cell types", topCounts(e.cell_types) || "–"],
      ["E-types", topCounts(e.etypes) || "–"],
      ["Topology", topCounts(e.topology) || "–"],
      ["Licence", e.licence || "not stated"],
      ["Attribution", e.attribution || "not stated"],
      ["Source", e.source],
      ["Path", e.path || "–"]
    ];
    d.appendChild(table(["Field", "Value"], rows));
    if (e.error) d.appendChild(el("div", { class: "ne-status error", text: e.error }));
    var actions = el("div", { class: "fpv-toolbar" });
    if (e.kind === "network") actions.appendChild(embodyButton(e.name, e.path ? { kind: "library", path: e.path } : workspaceSource()));
    if (e.kind === "sonata_circuit") actions.appendChild(embodyButton(e.name, null));
    if (e.path && (e.kind === "network")) {
      actions.appendChild(el("button", { class: "btn small", type: "button", text: "Analyse circuit", onclick: function () {
        st.an.source = "library"; st.an.path = e.path; setTab("analytics"); runAnalytics();
      } }));
    }
    if (e.path && e.kind === "morphology") {
      ["a", "b"].forEach(function (slot) {
        actions.appendChild(el("button", { class: "btn small", type: "button", text: "View as " + slot.toUpperCase(), onclick: function () {
          setTab("morphology"); loadMorph(slot, { kind: "library", path: e.path }, e.species);
        } }));
      });
      actions.appendChild(el("button", { class: "btn small", type: "button", text: "Simulate", onclick: function () {
        st.sn.cell = { kind: "library", path: e.path }; st.sn.cellLabel = e.name; st.sn.species = e.species || ""; setTab("single");
      } }));
    }
    d.appendChild(actions);
    if (e.kind === "sonata_circuit" && e.path) d.appendChild(sonataPanel(e));
    if (e.provenance) d.appendChild(el("details", {}, [el("summary", { text: "Provenance" }), el("pre", { class: "ne-pre", text: JSON.stringify(e.provenance, null, 2) })]));
    if (e.detail && Object.keys(e.detail).length) d.appendChild(el("details", {}, [el("summary", { text: "Details" }), el("pre", { class: "ne-pre", text: JSON.stringify(e.detail, null, 2) })]));
    return d;
  }

  // ------------------------------------------------------------ analytics

  function analyticsSource() {
    if (st.an.source === "library") return st.an.path ? { kind: "library", path: st.an.path } : null;
    return workspaceSource();
  }

  function runAnalytics() {
    var source = analyticsSource();
    if (!source) { status("Choose a workspace network or a library snapshot first.", true); return; }
    var req = { source: source, options: { grouping: st.an.grouping } };
    st.an.request = req;
    st.an.drill = null;
    busy(api("/api/neuro/analytics", req), "Analysing the circuit").then(function (d) {
      st.an.result = d;
      if (st.tab === "analytics") render();
    }).catch(function () {});
  }

  function pathwayValue(p, i, metric) {
    var c = p.connections[i];
    if (metric === "count") return c;
    if (metric === "weight") return c ? p.weight_sum[i] / c : null;
    if (metric === "inhibitory") return c ? p.inhibitory[i] / c : null;
    return p.possible[i] ? c / p.possible[i] : null;
  }

  function renderAnalytics(body) {
    var networks = st.lib.entries.filter(function (e) { return e.kind === "network" && e.path; });
    var pathSel = select([["", "Library snapshot…"]].concat(networks.map(function (e) { return [e.path, e.name]; })), st.an.path,
      function (v) { st.an.path = v; }, "library snapshot");
    body.appendChild(el("div", { class: "fpv-toolbar" }, [
      select([["workspace", "Active workspace (last saved snapshot)"], ["library", "Library snapshot"]], st.an.source, function (v) { st.an.source = v; render(); }, "source"),
      st.an.source === "library" ? pathSel : null,
      select([["population", "Group by population"], ["cell_type", "Group by cell type"], ["etype", "Group by e-type"], ["region", "Group by region"], ["topology", "Group by topology"], ["sign", "Group by sign"]],
        st.an.grouping, function (v) { st.an.grouping = v; }, "grouping"),
      el("button", { class: "btn small", type: "button", text: "Analyse", onclick: runAnalytics }),
      st.an.result && st.an.request ? embodyButton(st.an.result.label, st.an.request.source) : null
    ]));
    var d = st.an.result;
    if (!d) {
      body.appendChild(el("div", { class: "ne-hint", text: "Workspaces are read from their last saved snapshot, so analysis never pauses a running network." }));
      return;
    }
    var a = d.analytics;
    body.appendChild(el("div", { class: "ne-hint", text: d.label + " · " + a.nodes + " cells · " + a.connections + " chemical + " + a.electrical_connections + " electrical connections · step " + a.step + " · " + fmt(d.wall_ms, 3) + " ms" }));
    var grid = el("div", { class: "ne-grid2" });
    var left = el("div");
    left.appendChild(el("div", { class: "fpv-toolbar" }, [
      select([["probability", "Connection probability"], ["count", "Connection count"], ["weight", "Mean weight"], ["inhibitory", "Inhibitory share"]],
        st.an.metric, function (v) { st.an.metric = v; render(); }, "metric")
    ]));
    left.appendChild(heatmap(a.pathways, st.an.metric));
    grid.appendChild(left);
    var right = el("div");
    right.appendChild(table(["Group", "Cells", "Exc", "Inh", "Mean in", "Mean out"], a.groups.map(function (g) {
      return [g.name, g.nodes, g.excitatory, g.inhibitory, fmt(g.mean_in_degree, 2), fmt(g.mean_out_degree, 2)];
    })));
    right.appendChild(table(["Matrix", "Size", "Connections", "Density", "Mean |w|"], a.matrices.map(function (m) {
      return [m.label, m.rows + "×" + m.cols, m.connections, fmt(m.density, 3), fmt(m.mean_abs_weight, 3)];
    })));
    var ei = a.ei;
    right.appendChild(table(["E/I", "Excitatory", "Inhibitory"], [
      ["Connections", ei.excitatory_connections, ei.inhibitory_connections],
      ["Total weight", fmt(ei.excitatory_weight, 3), fmt(ei.inhibitory_weight, 3)]
    ]));
    grid.appendChild(right);
    body.appendChild(grid);
    var charts = el("div", { class: "ne-charts" }, [
      histogram(a.in_degree, "In-degree", "inputs"),
      histogram(a.out_degree, "Out-degree", "outputs"),
      histogram(a.weights, "Weights", ""),
      a.delays_ms ? histogram(a.delays_ms, "Delays", "ms") : null,
      histogram(ei.inhibitory_share, "Inhibitory share of input per cell", "")
    ]);
    body.appendChild(charts);
    if (st.an.drill) body.appendChild(drillTable(st.an.drill));
  }

  function heatmap(p, metric) {
    var n = p.groups.length;
    var box = el("div", { class: "ne-chart" });
    if (!n) { box.appendChild(el("div", { class: "ne-hint", text: "no groups" })); return box; }
    var cell = Math.max(10, Math.min(36, Math.floor(420 / n)));
    var pad = { l: 120, t: 8, r: 8, b: 110 };
    var c = canvas(pad.l + n * cell + pad.r, pad.t + n * cell + pad.b);
    var vals = [];
    for (var i = 0; i < n * n; i++) vals.push(pathwayValue(p, i, metric));
    var max = 0;
    vals.forEach(function (v) { if (v !== null && v > max) max = v; });
    var ctx = c.ctx;
    for (var r = 0; r < n; r++) {
      for (var q = 0; q < n; q++) {
        var v = vals[r * n + q];
        ctx.fillStyle = v === null || p.connections[r * n + q] === 0 ? EMPTY : seqColour(max > 0 ? v / max : 0);
        ctx.fillRect(pad.l + q * cell + 1, pad.t + r * cell + 1, cell - 2, cell - 2);
      }
    }
    ctx.fillStyle = MUTED;
    ctx.font = "11px sans-serif";
    p.groups.forEach(function (g, k) {
      var label = g.length > 16 ? g.slice(0, 15) + "…" : g;
      ctx.fillText(label, pad.l - ctx.measureText(label).width - 6, pad.t + k * cell + cell / 2 + 4);
      ctx.save();
      ctx.translate(pad.l + k * cell + cell / 2 + 4, pad.t + n * cell + 6);
      ctx.rotate(Math.PI / 3);
      ctx.fillText(label, 0, 0);
      ctx.restore();
    });
    var at = function (ev) {
      var rect = c.node.getBoundingClientRect();
      var q2 = Math.floor((ev.clientX - rect.left - pad.l) / cell);
      var r2 = Math.floor((ev.clientY - rect.top - pad.t) / cell);
      return q2 >= 0 && r2 >= 0 && q2 < n && r2 < n ? [r2, q2] : null;
    };
    c.node.addEventListener("mousemove", function (ev) {
      var hit = at(ev);
      if (!hit) { hideTip(); return; }
      var k = hit[0] * n + hit[1];
      showTip(ev, [
        p.groups[hit[0]] + " → " + p.groups[hit[1]],
        p.connections[k] + " of " + p.possible[k] + " possible (p " + fmt(p.possible[k] ? p.connections[k] / p.possible[k] : null, 3) + ")",
        "mean weight " + fmt(p.connections[k] ? p.weight_sum[k] / p.connections[k] : null, 3),
        p.excitatory[k] + " excitatory · " + p.inhibitory[k] + " inhibitory",
        "click to list the connections"
      ]);
    });
    c.node.addEventListener("mouseleave", hideTip);
    c.node.addEventListener("click", function (ev) {
      var hit = at(ev);
      if (hit) drill(p.groups, p.groups[hit[0]], p.groups[hit[1]]);
    });
    box.appendChild(c.node);
    box.appendChild(el("div", { class: "ne-legend" }, [
      el("span", { class: "ne-ramp" }), el("span", { text: "0 – " + fmt(max, 3) + " (" + metric + "); dark grey = no connections. Rows are presynaptic." })
    ]));
    return box;
  }

  function drill(groups, pre, post) {
    var req = st.an.request;
    if (!req) return;
    busy(api("/api/neuro/analytics/drill", { source: req.source, options: req.options, groups: groups, pre_group: pre, post_group: post, limit: 200 }), "Listing connections")
      .then(function (d) { st.an.drill = d; if (st.tab === "analytics") render(); }).catch(function () {});
  }

  function drillTable(d) {
    var box = el("div", { class: "ne-detail" });
    box.appendChild(el("h3", { text: d.pre_group + " → " + d.post_group + " (" + d.total + " connections, strongest first)" }));
    box.appendChild(table(["Pre", "Post", "Weight", "Matrix", "Delay (ms)", ""], d.rows.map(function (r) {
      var sim = el("button", { class: "btn ghost small", type: "button", text: "Simulate pre", onclick: function () {
        st.sn.cell = { kind: "network", source: st.an.request.source, cell: r.pre };
        st.sn.cellLabel = r.pre_label;
        setTab("single");
      } });
      return [r.pre_label, r.post_label, fmt(r.weight, 3), r.matrix, fmt(r.delay_ms, 3), sim];
    })));
    return box;
  }

  // ------------------------------------------------------------ morphology

  function loadMorph(slot, cell, species) {
    var sp = species || st.morph.species || null;
    busy(api("/api/neuro/morphology", { cell: cell, species: sp }), "Analysing the morphology").then(function (r) {
      st.morph[slot] = { cell: cell, report: r };
      st.morph.rows = null;
      if (st.tab === "morphology") render();
    }).catch(function () {});
  }

  function cellPicker(onPick, withNetwork) {
    var morphs = st.lib.entries.filter(function (e) { return e.kind === "morphology" && e.path; });
    var wrap = el("span", { class: "ne-inline" });
    var cls = select([["unipolar", "Canonical unipolar (insect)"], ["multipolar", "Canonical multipolar"], ["bipolar", "Canonical bipolar"], ["pseudo_unipolar", "Canonical pseudo-unipolar"], ["anaxonal", "Canonical anaxonal"]],
      "unipolar", function () {}, "canonical class");
    wrap.appendChild(cls);
    wrap.appendChild(el("button", { class: "btn small", type: "button", text: "Use", onclick: function () { onPick({ kind: "canonical", "class": cls.value }, "canonical " + cls.value); } }));
    if (morphs.length) {
      var lib = select([["", "Library morphology…"]].concat(morphs.map(function (e) { return [e.path, e.name]; })), "", function (v) {
        if (v) onPick({ kind: "library", path: v }, v);
      }, "library morphology");
      wrap.appendChild(lib);
    }
    var file = el("input", { type: "file", accept: ".swc,.asc", class: "ne-file" });
    file.addEventListener("change", function () {
      var f = file.files && file.files[0];
      if (!f) return;
      f.text().then(function (content) {
        var ext = f.name.toLowerCase().slice(-4) === ".asc" ? "asc" : "swc";
        onPick({ kind: "upload", name: f.name, format: ext, content: content }, f.name);
      });
    });
    wrap.appendChild(el("label", { class: "ne-upload" }, ["File ", file]));
    if (withNetwork && st.sn.cell.kind === "network") wrap.appendChild(el("span", { class: "ne-hint", text: "network cell: " + st.sn.cellLabel }));
    return wrap;
  }

  function renderMorphology(body) {
    var species = el("input", { class: "ne-input", placeholder: "Species (e.g. Drosophila melanogaster)", value: st.morph.species });
    species.addEventListener("change", function () { st.morph.species = species.value; });
    body.appendChild(el("div", { class: "fpv-toolbar" }, [species]));
    ["a", "b"].forEach(function (slot) {
      body.appendChild(el("div", { class: "fpv-toolbar" }, [
        el("strong", { text: slot.toUpperCase() + ":" }),
        cellPicker(function (cell) { loadMorph(slot, cell); }, false)
      ]));
    });
    var row = el("div", { class: "ne-grid2" });
    ["a", "b"].forEach(function (slot) {
      var s = st.morph[slot];
      row.appendChild(s ? morphPanel(s.report) : el("div", { class: "ne-hint", text: "Slot " + slot.toUpperCase() + " is empty." }));
    });
    body.appendChild(row);
    if (st.morph.a && st.morph.b && st.morph.a.cell && st.morph.b.cell) {
      body.appendChild(el("button", { class: "btn small", type: "button", text: "Compare A and B", onclick: function () {
        busy(api("/api/neuro/morphology/compare", { a: { cell: st.morph.a.cell, species: st.morph.species || null }, b: { cell: st.morph.b.cell, species: st.morph.species || null } }), "Comparing")
          .then(function (d) { st.morph.rows = d.rows; render(); }).catch(function () {});
      } }));
      if (st.morph.rows) {
        body.appendChild(table(["Metric", "Unit", "A", "B", "B/A"], st.morph.rows.map(function (r) {
          return [r.metric, r.unit, fmt(r.a, 4), fmt(r.b, 4), fmt(r.ratio, 3)];
        })));
      }
    }
  }

  function morphPanel(r) {
    var box = el("div", { class: "ne-detail" });
    var inf = r.inference;
    var m = r.metrics;
    box.appendChild(el("h3", { text: r.name }));
    box.appendChild(el("div", { class: "ne-hint", text: inf["class"] + " (confidence " + fmt(inf.confidence, 2) + ") · soma " +
      (inf.soma_on_path === true ? "on" : inf.soma_on_path === false ? "off" : "unknown relative to") + " the signal path · " + r.origin }));
    box.appendChild(morphView(r));
    var legend = el("div", { class: "ne-legend" });
    [2, 3, 4].forEach(function (t) {
      legend.appendChild(el("span", { class: "ne-swatch", style: "background:" + SECTION[t][0] }));
      legend.appendChild(el("span", { text: SECTION[t][1] }));
    });
    legend.appendChild(el("span", { class: "ne-swatch", style: "background:" + SIZ }));
    legend.appendChild(el("span", { text: "spike initiation zone (SIZ)" }));
    box.appendChild(legend);
    var rel = m.soma_relation;
    box.appendChild(table(["Morphometric", "Value"], [
      ["Total length (µm)", fmt(m.total_length_um, 4)],
      ["Sections / bifurcations / tips", m.sections + " / " + m.bifurcations + " / " + m.terminations],
      ["Stems", m.stems],
      ["Max branch order", m.max_branch_order],
      ["Max path distance (µm)", fmt(m.max_path_distance_um, 4)],
      ["Soma radius (µm)", fmt(m.soma.radius_um, 3)],
      ["Soma to tree centroid (µm)", fmt(rel.soma_to_tree_centroid_um, 3)],
      ["Junction path (µm)", fmt(rel.junction_path_um, 3)],
      ["SIZ path / straight (µm)", fmt(rel.siz_path_um, 3) + " / " + fmt(rel.siz_euclid_um, 3)]
    ]));
    var domains = {};
    (r.measurements || []).forEach(function (k) {
      (domains[k.structural_domain] = domains[k.structural_domain] || []).push(k);
    });
    Object.keys(domains).forEach(function (dom) {
      var rows = domains[dom].map(function (k) {
        var head = k.measurement_items.filter(function (i) { return i.name === "raw"; })[0] ||
          k.measurement_items.filter(function (i) { return i.name === "mean"; })[0] || k.measurement_items[0];
        return [k.pref_label, head ? fmt(head.value, 4) : "–", head ? head.unit : "", head ? head.name : ""];
      });
      box.appendChild(el("details", {}, [el("summary", { text: dom.replace(/_/g, " ") + " (" + rows.length + " measurements)" }), table(["Measurement", "Value", "Unit", "Statistic"], rows)]));
    });
    if (m.sholl_crossings && m.sholl_crossings.length) {
      box.appendChild(histogram({ lo: 0, hi: m.sholl_step_um * m.sholl_crossings.length, counts: m.sholl_crossings, total: m.sholl_crossings.reduce(function (s, x) { return s + x; }, 0), mean: NaN }, "Sholl crossings", "µm"));
    }
    return box;
  }

  function morphView(r, markers) {
    var c = canvas(420, 340);
    var R = r.render;
    var draw = function () {
      var ctx = c.ctx;
      ctx.clearRect(0, 0, c.w, c.h);
      var cy = Math.cos(st.morph.yaw), sy = Math.sin(st.morph.yaw), cp = Math.cos(st.morph.pitch), sp = Math.sin(st.morph.pitch);
      var s = (Math.min(c.w, c.h) * 0.45 / Math.max(1, R.extent)) * st.morph.zoom;
      var o = R.soma_centre;
      var proj = function (p) {
        var x = p[0] - o[0], y = p[1] - o[1], z = p[2] - o[2];
        var x1 = cy * x + sy * z, z1 = -sy * x + cy * z;
        var y1 = cp * y - sp * z1;
        return [c.w / 2 + x1 * s, c.h / 2 - y1 * s];
      };
      ctx.lineCap = "round";
      R.segments.forEach(function (g) {
        var a = proj(g.a), b = proj(g.b);
        ctx.strokeStyle = (SECTION[g.section_type] || [SERIES[4]])[0];
        ctx.lineWidth = Math.max(0.6, Math.min(6, (g.da + g.db) * 0.5 * s));
        ctx.beginPath(); ctx.moveTo(a[0], a[1]); ctx.lineTo(b[0], b[1]); ctx.stroke();
      });
      if (R.soma_present) {
        var so = proj(R.soma_centre);
        ctx.fillStyle = MUTED;
        ctx.beginPath(); ctx.arc(so[0], so[1], Math.max(3, R.soma_radius * s), 0, Math.PI * 2); ctx.fill();
      }
      if (R.junction) {
        var j = proj(R.junction);
        ctx.strokeStyle = INK; ctx.lineWidth = 1.5;
        ctx.beginPath(); ctx.arc(j[0], j[1], 5, 0, Math.PI * 2); ctx.stroke();
      }
      (markers || []).forEach(function (m) {
        var q = proj(m.xyz);
        ctx.fillStyle = m.colour;
        ctx.beginPath(); ctx.arc(q[0], q[1], 2.5, 0, Math.PI * 2); ctx.fill();
      });
      if (R.siz) {
        var z = proj(R.siz);
        ctx.fillStyle = SIZ;
        ctx.beginPath(); ctx.arc(z[0], z[1], 6, 0, Math.PI * 2); ctx.fill();
        ctx.fillStyle = INK; ctx.font = "11px sans-serif";
        ctx.fillText("SIZ", z[0] + 8, z[1] - 6);
      }
    };
    c.node.addEventListener("mousedown", function (ev) { st.morph.drag = [ev.clientX, ev.clientY]; });
    window.addEventListener("mouseup", function () { st.morph.drag = null; });
    c.node.addEventListener("mousemove", function (ev) {
      if (!st.morph.drag) return;
      st.morph.yaw += (ev.clientX - st.morph.drag[0]) * 0.01;
      st.morph.pitch = Math.max(-1.5, Math.min(1.5, st.morph.pitch + (ev.clientY - st.morph.drag[1]) * 0.01));
      st.morph.drag = [ev.clientX, ev.clientY];
      draw();
    });
    c.node.addEventListener("wheel", function (ev) {
      ev.preventDefault();
      st.morph.zoom = Math.max(0.2, Math.min(20, st.morph.zoom * (ev.deltaY < 0 ? 1.1 : 0.9)));
      draw();
    }, { passive: false });
    draw();
    var box = el("div", {}, [c.node]);
    if (R.decimated) box.appendChild(el("div", { class: "ne-hint", text: "Large tree: drawn decimated." }));
    box.appendChild(el("div", { class: "ne-hint", text: "Drag to rotate, wheel to zoom. Open circle: junction of the primary neurite." }));
    return box;
  }

  // ------------------------------------------------------------ single neuron

  function loadForm() {
    if (st.sn.schema) return Promise.resolve();
    return api("/api/neuro/forms/single-neuron").then(function (d) {
      st.sn.schema = d.schema;
      st.sn.values = d.defaults;
      st.sn.maxCoordinates = d.max_coordinates || 32;
    });
  }

  function activeFields(fs, values) {
    var out = [];
    fs.schema.blocks.forEach(function (b) {
      b.fields.forEach(function (f) { out.push([b, f]); });
      if (b.variants && b.variants.length) {
        var chosen = (values[b.key] || {}).variant;
        var v = b.variants.filter(function (x) { return x.key === chosen; })[0] || b.variants[0];
        v.fields.forEach(function (f) { out.push([b, f]); });
      }
    });
    return out;
  }

  function coordinateCount(fs, values) {
    return activeFields(fs, values).reduce(function (n, bf) {
      var v = (values[bf[0].key] || {})[bf[1].key];
      return bf[1].scannable && Array.isArray(v) ? n * Math.max(1, v.length) : n;
    }, 1);
  }

  function fieldInput(fs, block, f) {
    var vals = fs.values[block.key] = fs.values[block.key] || {};
    var v = vals[f.key];
    if (v === undefined || v === null) v = vals[f.key] = f["default"];
    if (f.kind === "bool") {
      var cb = el("input", { type: "checkbox" });
      cb.checked = !!v;
      cb.addEventListener("change", function () { vals[f.key] = cb.checked; });
      return cb;
    }
    if (f.kind === "enum") {
      return select(f.options.map(function (o) { return [o[0], o[1]]; }), v, function (x) { vals[f.key] = x; }, f.title);
    }
    if (f.kind === "text") {
      var t = el("input", { class: "ne-input", value: v || "" });
      t.addEventListener("change", function () { vals[f.key] = t.value; });
      return t;
    }
    var listOk = f.scannable || f.kind === "number_list";
    var input = el("input", { class: "ne-input ne-number", value: Array.isArray(v) ? v.join(", ") : (v === null ? "" : String(v)),
      title: listOk ? "A value, or a comma-separated list (each value runs as its own configuration; every combination of scanned fields runs)" : "" });
    input.addEventListener("change", function () {
      var parts = input.value.split(/[,;\s]+/).filter(function (s) { return s !== ""; }).map(Number).filter(function (x) { return isFinite(x); });
      if (f.kind === "integer") parts = parts.map(Math.round);
      if (!parts.length) vals[f.key] = f.kind === "number_list" ? [] : f["default"];
      else if (parts.length === 1 && f.kind !== "number_list") vals[f.key] = parts[0];
      else vals[f.key] = listOk ? parts : parts[0];
      render();
    });
    return input;
  }

  function renderForm(body, fs) {
    var schema = fs.schema;
    var groups = {};
    schema.blocks.slice().sort(function (a, b) { return a.group_order - b.group_order; }).forEach(function (b) {
      (groups[b.group] = groups[b.group] || []).push(b);
    });
    Object.keys(groups).forEach(function (g) {
      var section = el("fieldset", { class: "ne-fieldset" }, [el("legend", { text: g })]);
      groups[g].forEach(function (b) {
        section.appendChild(el("div", { class: "ne-block-title", text: b.title, title: b.description || null }));
        var vals = fs.values[b.key] = fs.values[b.key] || {};
        if (b.variants && b.variants.length) {
          section.appendChild(el("div", { class: "ne-field" }, [
            el("label", { text: "Protocol" }),
            select(b.variants.map(function (v) { return [v.key, v.title]; }), vals.variant || b.variants[0].key, function (x) { vals.variant = x; render(); }, b.title)
          ]));
        }
        activeFields(fs, fs.values).filter(function (bf) { return bf[0].key === b.key; }).forEach(function (bf) {
          var f = bf[1];
          if (fs.hidden && fs.hidden.indexOf(f.key) >= 0) return;
          var changed = fs.proposal && fs.proposal.filter(function (c) { return c.block === b.key && c.key === f.key; })[0];
          section.appendChild(el("div", { class: "ne-field" + (changed ? " proposed" : ""), title: f.description || null }, [
            el("label", { text: f.title + (f.unit ? " (" + f.unit + ")" : "") + (f.scannable ? " ⋯" : "") }),
            fieldInput(fs, b, f)
          ]));
        });
      });
      body.appendChild(section);
    });
  }

  function renderProposal(body, fs) {
    var p = fs.proposal;
    if (!p) return;
    var box = el("div", { class: "ne-proposal" }, [el("strong", { text: "Proposed changes (" + p.length + ")" })]);
    if (fs.proposalError) box.appendChild(el("div", { class: "ne-status error", text: fs.proposalError }));
    box.appendChild(table(["Keep", "Field", "Now", "Proposed"], p.map(function (c) {
      var cb = el("input", { type: "checkbox" });
      cb.checked = c.keep !== false;
      cb.addEventListener("change", function () { c.keep = cb.checked; });
      return [cb, c.title, JSON.stringify(c.from), JSON.stringify(c.to)];
    })));
    box.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn small", type: "button", text: "Accept selected", onclick: function () {
        p.forEach(function (c) {
          if (c.keep === false) return;
          fs.values[c.block] = fs.values[c.block] || {};
          fs.values[c.block][c.key] = c.to;
        });
        fs.proposal = null;
        if (fs.onAccept) fs.onAccept();
        render();
      } }),
      el("button", { class: "btn ghost small", type: "button", text: "Reject all", onclick: function () { fs.proposal = null; render(); } })
    ]));
    body.appendChild(box);
  }

  function runSimulation() {
    st.sn.busy = true;
    render();
    var req = { cell: st.sn.cell, form: st.sn.values, species: st.sn.species || null, model: st.sn.model, preset: st.sn.preset };
    busy(api("/api/neuro/simulate", req), "Simulating " + st.sn.cellLabel).then(function (d) {
      st.sn.runs = d.runs;
      st.sn.coord = 0;
      st.sn.sweep = -1;
    }).catch(function () {}).then(function () { st.sn.busy = false; if (st.tab === "single") render(); });
  }

  function renderSingle(body) {
    if (!st.sn.schema) {
      body.appendChild(el("div", { class: "ne-hint", text: "Loading the form…" }));
      loadForm().then(render).catch(function (e) { status("Form: " + e.message, true); });
      return;
    }
    var species = el("input", { class: "ne-input", placeholder: "Species", value: st.sn.species });
    species.addEventListener("change", function () { st.sn.species = species.value; });
    body.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("strong", { text: "Cell: " + st.sn.cellLabel }),
      cellPicker(function (cell, label) { st.sn.cell = cell; st.sn.cellLabel = label; render(); }, true),
      species,
      select([["izh", "Izhikevich"], ["lif", "LIF"], ["aarnn", "AARNN default"]], st.sn.model, function (v) { st.sn.model = v; }, "model"),
      select(["RS", "IB", "CH", "FS", "LTS", "RZ", "TC"].map(function (p) { return [p, p]; }), st.sn.preset, function (v) { st.sn.preset = v; }, "preset")
    ]));
    var cols = el("div", { class: "ne-grid2" });
    var left = el("div");
    renderProposal(left, st.sn);
    renderForm(left, st.sn);
    var n = coordinateCount(st.sn, st.sn.values);
    left.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn", type: "button", text: n > 1 ? "Run scan (" + n + " coordinates)" : "Run", disabled: st.sn.busy || n > st.sn.maxCoordinates, onclick: runSimulation }),
      el("button", { class: "btn ghost small", type: "button", text: "Defaults", onclick: function () { st.sn.schema = null; st.sn.proposal = null; render(); } }),
      n > st.sn.maxCoordinates ? el("span", { class: "ne-status error", text: n + " coordinates; at most " + st.sn.maxCoordinates + " per web request" }) : null
    ]));
    renderPlacement(left);
    cols.appendChild(left);
    var right = el("div");
    renderResults(right);
    cols.appendChild(right);
    body.appendChild(cols);
  }

  function renderResults(box) {
    var runs = st.sn.runs;
    if (!runs || !runs.length) {
      box.appendChild(el("div", { class: "ne-hint", text: "Results appear here. The depth tier follows the network's resource policy unless fixed in Setup." }));
      return;
    }
    var run = runs[Math.min(st.sn.coord, runs.length - 1)];
    var res = run.result;
    var bar = el("div", { class: "fpv-toolbar" });
    if (runs.length > 1) bar.appendChild(select(runs.map(function (r, i) { return [i, r.label]; }), st.sn.coord, function (v) { st.sn.coord = Number(v); st.sn.sweep = -1; render(); }, "coordinate"));
    bar.appendChild(select([[-1, "All sweeps"]].concat(res.sweeps.map(function (s, i) { return [i, s.label]; })), st.sn.sweep, function (v) { st.sn.sweep = Number(v); render(); }, "sweep"));
    bar.appendChild(el("button", { class: "btn ghost small", type: "button", text: "CSV", onclick: function () { downloadCsv(res); } }));
    box.appendChild(bar);
    var cell = res.cell;
    box.appendChild(el("div", { class: "ne-hint", text: cell.name + " · " + cell.topology + " · soma " + (cell.soma_on_path === true ? "on" : cell.soma_on_path === false ? "off" : "?") +
      " path · tier " + cell.tier + " (" + cell.tier_reason + ") · " + cell.compartments + " compartments · dt " + cell.dt_ms + " ms · " + fmt(res.wall_ms, 3) + " ms wall" +
      (res.rheobase_na !== null && res.rheobase_na !== undefined ? " · rheobase " + fmt(res.rheobase_na, 3) + " nA" : "") }));
    (res.notes || []).forEach(function (n) { box.appendChild(el("div", { class: "ne-hint", text: n })); });
    if (res.synapses) box.appendChild(placementSummary(res.synapses));
    var sweeps = st.sn.sweep >= 0 ? [res.sweeps[st.sn.sweep]] : res.sweeps;
    var sites = res.sweeps.length ? res.sweeps[0].traces.map(function (t) { return t.site; }) : [];
    sites.forEach(function (site, si) {
      box.appendChild(linePlot(site + " (mV)", sweeps.map(function (s, k) {
        var t = s.traces[si];
        return { name: s.label, dt: t.dt_ms, values: t.values, colour: sweeps.length === 1 ? SERIES[si % SERIES.length] : SERIES[k % SERIES.length] };
      }), 200));
    });
    box.appendChild(linePlot("Stimulus (nA)", sweeps.map(function (s, k) {
      return { name: s.label, dt: s.stimulus_na.dt_ms, values: s.stimulus_na.values, colour: SERIES[k % SERIES.length] };
    }), 90));
    if (res.sweeps.length > 1) {
      var fi = res.sweeps.filter(function (s) { return s.amplitude_na !== null && s.amplitude_na !== undefined; })
        .map(function (s) { return [s.amplitude_na, s.features.mean_frequency_hz || 0]; });
      if (fi.length > 1) box.appendChild(scatter("f–I: mean frequency (Hz) vs amplitude (nA)", fi));
    }
    var s0 = sweeps[0];
    var feats = s0.features;
    var rows = [
      ["spike_count", feats.spike_count],
      ["soma/SIZ AP amplitude ratio", fmt(feats.soma_siz_amplitude_ratio, 3)],
      ["input resistance (MΩ)", fmt(feats.input_resistance_mohm, 4)]
    ];
    Object.keys(feats.efel || {}).forEach(function (k) { rows.push([k, fmt(feats.efel[k], 4)]); });
    box.appendChild(el("details", { open: true }, [el("summary", { text: "E-features (eFEL names) for " + s0.label }), table(["Feature", "Value"], rows)]));
  }

  function linePlot(title, series, height) {
    var box = el("div", { class: "ne-chart" }, [el("div", { class: "ne-chart-title", text: title })]);
    var c = canvas(560, height);
    var pad = { l: 44, r: 8, t: 6, b: 18 };
    var lo = Infinity, hi = -Infinity, tmax = 0;
    series.forEach(function (s) {
      for (var i = 0; i < s.values.length; i++) { var v = s.values[i]; if (v < lo) lo = v; if (v > hi) hi = v; }
      tmax = Math.max(tmax, s.dt * s.values.length);
    });
    if (!isFinite(lo)) { box.appendChild(el("div", { class: "ne-hint", text: "no samples" })); return box; }
    if (hi - lo < 1e-9) { hi += 1; lo -= 1; }
    var w = c.w - pad.l - pad.r, h = c.h - pad.t - pad.b;
    var X = function (t) { return pad.l + w * t / Math.max(tmax, 1e-9); };
    var Y = function (v) { return pad.t + h * (1 - (v - lo) / (hi - lo)); };
    var ctx = c.ctx;
    ctx.strokeStyle = GRID; ctx.lineWidth = 1;
    ctx.beginPath(); ctx.moveTo(pad.l, pad.t + h + 0.5); ctx.lineTo(pad.l + w, pad.t + h + 0.5); ctx.stroke();
    ctx.fillStyle = MUTED; ctx.font = "10px sans-serif";
    ctx.fillText(fmt(hi, 3), 2, pad.t + 8); ctx.fillText(fmt(lo, 3), 2, pad.t + h);
    var tLabel = fmt(tmax, 4) + " ms";
    ctx.fillText(tLabel, pad.l + w - ctx.measureText(tLabel).width, c.h - 4);
    series.forEach(function (s) {
      // Min/max per pixel column keeps spikes visible on long sweeps.
      ctx.strokeStyle = s.colour; ctx.lineWidth = 1.5;
      ctx.beginPath();
      var per = Math.max(1, Math.floor(s.values.length / w));
      for (var i = 0; i < s.values.length; i += per) {
        var mn = Infinity, mx = -Infinity;
        for (var k = i; k < Math.min(s.values.length, i + per); k++) { var v = s.values[k]; if (v < mn) mn = v; if (v > mx) mx = v; }
        var x = X(i * s.dt);
        if (i === 0) ctx.moveTo(x, Y(mn)); else ctx.lineTo(x, Y(mn));
        if (mx !== mn) ctx.lineTo(x, Y(mx));
      }
      ctx.stroke();
    });
    c.node.addEventListener("mousemove", function (ev) {
      var rect = c.node.getBoundingClientRect();
      var t = (ev.clientX - rect.left - pad.l) / w * tmax;
      if (t < 0 || t > tmax) { hideTip(); return; }
      var lines = [fmt(t, 4) + " ms"];
      series.slice(0, 8).forEach(function (s) {
        var i = Math.min(s.values.length - 1, Math.max(0, Math.round(t / s.dt)));
        lines.push(s.name + ": " + fmt(s.values[i], 4));
      });
      showTip(ev, lines);
    });
    c.node.addEventListener("mouseleave", hideTip);
    box.appendChild(c.node);
    if (series.length > 1) {
      var legend = el("div", { class: "ne-legend" });
      series.slice(0, 8).forEach(function (s) {
        legend.appendChild(el("span", { class: "ne-swatch", style: "background:" + s.colour }));
        legend.appendChild(el("span", { text: s.name }));
      });
      if (series.length > 8) legend.appendChild(el("span", { text: "+" + (series.length - 8) + " more (colours repeat; pick one sweep to isolate it)" }));
      box.appendChild(legend);
    }
    return box;
  }

  function scatter(title, pts) {
    var box = el("div", { class: "ne-chart" }, [el("div", { class: "ne-chart-title", text: title })]);
    var c = canvas(320, 170);
    var pad = { l: 40, r: 8, t: 8, b: 20 };
    var xs = pts.map(function (p) { return p[0]; }), ys = pts.map(function (p) { return p[1]; });
    var x0 = Math.min.apply(null, xs), x1 = Math.max.apply(null, xs), y1 = Math.max.apply(null, ys.concat([1]));
    if (x1 - x0 < 1e-9) { x1 += 1; }
    var X = function (x) { return pad.l + (c.w - pad.l - pad.r) * (x - x0) / (x1 - x0); };
    var Y = function (y) { return c.h - pad.b - (c.h - pad.t - pad.b) * y / y1; };
    var ctx = c.ctx;
    ctx.strokeStyle = SERIES[0]; ctx.lineWidth = 2;
    ctx.beginPath();
    pts.forEach(function (p, i) { if (i) ctx.lineTo(X(p[0]), Y(p[1])); else ctx.moveTo(X(p[0]), Y(p[1])); });
    ctx.stroke();
    ctx.fillStyle = SERIES[0];
    pts.forEach(function (p) { ctx.beginPath(); ctx.arc(X(p[0]), Y(p[1]), 4, 0, Math.PI * 2); ctx.fill(); });
    ctx.fillStyle = MUTED; ctx.font = "10px sans-serif";
    ctx.fillText(fmt(y1, 3), 2, pad.t + 8);
    ctx.fillText(fmt(x0, 3), pad.l, c.h - 4);
    var t1 = fmt(x1, 3);
    ctx.fillText(t1, c.w - pad.r - ctx.measureText(t1).width, c.h - 4);
    c.node.addEventListener("mousemove", function (ev) {
      var rect = c.node.getBoundingClientRect();
      var mx = ev.clientX - rect.left;
      var best = null;
      pts.forEach(function (p) { var d = Math.abs(X(p[0]) - mx); if (!best || d < best[0]) best = [d, p]; });
      if (best && best[0] < 16) showTip(ev, [fmt(best[1][0], 4) + " nA", fmt(best[1][1], 4) + " Hz"]); else hideTip();
    });
    c.node.addEventListener("mouseleave", hideTip);
    box.appendChild(c.node);
    return box;
  }

  function downloadCsv(res) {
    var lines = ["sweep,site,t_ms,value"];
    res.sweeps.forEach(function (s) {
      s.traces.concat([{ site: "stimulus_nA", dt_ms: s.stimulus_na.dt_ms, values: s.stimulus_na.values }]).forEach(function (t) {
        for (var i = 0; i < t.values.length; i++) lines.push('"' + s.label.replace(/"/g, "'") + '",' + t.site + "," + (i * t.dt_ms).toFixed(4) + "," + t.values[i]);
      });
    });
    var a = el("a", { href: URL.createObjectURL(new Blob([lines.join("\n")], { type: "text/csv" })), download: "single-neuron.csv" });
    document.body.appendChild(a);
    a.click();
    setTimeout(function () { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
  }

  // ------------------------------------------------------------ jobs

  // Long work (conversion, streamed statistics, cells, campaigns) runs as a
  // server job: start it, poll its progress, cancel it, collect the result.
  function startJob(key, path, body, label) {
    return busy(api(path, body), label).then(function (d) {
      var job = { id: d.job, label: label, view: null };
      st.jobs[key] = job;
      render();
      return new Promise(function (resolve, reject) {
        var tick = function () {
          api("/api/neuro/jobs/" + encodeURIComponent(job.id)).then(function (v) {
            job.view = v;
            var bar = document.getElementById("ne-job-" + key);
            if (bar) fillJobRow(bar, key);
            if (v.running) { setTimeout(tick, 700); return; }
            delete st.jobs[key];
            if (v.error) { status(label + ": " + v.error, true); reject(new Error(v.error)); }
            else { status(""); resolve(v.result); }
            render();
          }).catch(function (e) { delete st.jobs[key]; status(label + ": " + e.message, true); reject(e); render(); });
        };
        tick();
      });
    });
  }

  function fillJobRow(row, key) {
    clear(row);
    var job = st.jobs[key];
    if (!job) return;
    var v = job.view || { progress: { stage: "", done: 0, total: 0, message: "" }, elapsed_s: 0, cancelled: false };
    var p = v.progress || {};
    var bar = el("progress", { max: p.total > 0 ? p.total : null, value: p.total > 0 ? p.done : null });
    row.appendChild(bar);
    row.appendChild(el("span", { class: "ne-hint", text: job.label + (p.stage ? " · " + p.stage : "") + (p.total > 0 ? " " + p.done + "/" + p.total : "") +
      (p.message ? " · " + p.message : "") + " · " + fmt(v.elapsed_s, 2) + " s" }));
    row.appendChild(v.cancelled ? el("span", { class: "ne-hint", text: "cancelling…" }) :
      el("button", { class: "btn ghost small", type: "button", text: "Cancel", onclick: function () {
        api("/api/neuro/jobs/" + encodeURIComponent(job.id) + "/cancel", {}).catch(function () {});
      } }));
  }

  function jobRow(key) {
    var row = el("div", { id: "ne-job-" + key, class: "fpv-toolbar ne-job" });
    fillJobRow(row, key);
    return row;
  }

  // ------------------------------------------------------------ SONATA

  // Cell binding of a SONATA conversion: body channels with cells behind
  // them (the layers carry the body's names whatever the cells).
  function cellBindingRows(cb) {
    var rows = [["Cells behind channels", "sensors " + cb.inputs_matched + "/" + cb.inputs + " · motors " + cb.outputs_matched + "/" + cb.outputs +
      " (SONATA conversion for " + cb.profile + ")"]];
    if ((cb.unmatched_inputs || []).length) rows.push(["Silent sensor channels", cb.unmatched_inputs.join(", ")]);
    if ((cb.unmatched_outputs || []).length) rows.push(["Undriven motors", el("span", { style: "color:" + SIZ, text: cb.unmatched_outputs.join(", ") })]);
    if (cb.virtual_cells_unbound) rows.push(["Unbound input cells", cb.virtual_cells_unbound + " left the network"]);
    return rows;
  }

  function cellBindingOfReport(b) {
    if (!b || typeof b !== "object") return null;
    var names = function (v) { return (v || []).map(function (x) { return typeof x === "string" ? x : (x && x.label) || JSON.stringify(x); }); };
    var i = b.inputs || {}, o = b.outputs || {};
    return { profile: b.profile || "", inputs_matched: i.matched || 0, inputs: i.channels || 0, outputs_matched: o.matched || 0, outputs: o.channels || 0,
      unmatched_inputs: names(i.unmatched), unmatched_outputs: names(o.unmatched), virtual_cells_unbound: b.virtual_cells_unbound || 0 };
  }

  function bytesText(b) {
    if (b >= 1e9) return fmt(b / 1e9, 2) + " GB";
    if (b >= 1e6) return fmt(b / 1e6, 2) + " MB";
    return fmt(b / 1e3, 2) + " kB";
  }

  function levelCost(ladder, depth, morph) {
    var cs = (ladder && ladder.costs) || [];
    for (var i = 0; i < cs.length; i++) if (cs[i].depth === depth && cs[i].morph === morph) return cs[i];
    return null;
  }

  function loadSonataMeta() {
    var s = st.son;
    var p = [];
    // Each level's estimated cost for this circuit (fidelity::estimate on
    // the server's budget), refreshed when the cell cap changes.
    var key = s.path + "|" + s.maxCells + "|" + (s.nodeSet ? 1 : 0);
    if (s.path && s.ladderKey !== key && !s.ladderLoading) {
      s.ladderLoading = true;
      var q = "path=" + encodeURIComponent(s.path) + (s.maxCells > 0 ? "&max_cells=" + s.maxCells : "") + (s.nodeSet ? "&node_set=" + encodeURIComponent(s.nodeSet) : "");
      var forPath = s.path;
      var done = function () { s.ladderLoading = false; };
      p.push(api("/api/neuro/sonata/fidelity?" + q).then(function (l) { if (s.path === forPath) { s.ladder = l; s.ladderKey = key; } })
        .catch(function () { s.ladderKey = key; return api("/api/neuro/sonata/fidelity").then(function (l) { if (!s.ladder) s.ladder = l; }); })
        .then(done, done));
    } else if (!s.ladder && !s.path) {
      p.push(api("/api/neuro/sonata/fidelity").then(function (l) { s.ladder = l; }));
    }
    if (!s.bodies) p.push(api("/api/neuro/embodiments").then(function (d) { s.bodies = (d.bodies || []).map(function (r) { return r.body.id; }); }));
    if (p.length) Promise.all(p).then(render).catch(function () {});
  }

  function levelList(levels, current, onPick, disabled, costOf) {
    var box = el("div", { class: "ne-levels" });
    levels.forEach(function (l) {
      var r = el("input", { type: "radio", name: "lvl-" + levels[0].name, disabled: disabled || !l.executable });
      r.checked = l.level === current;
      r.addEventListener("change", function () { onPick(l.level); });
      var c = costOf ? costOf(l.level) : null;
      var cost = c ? el("span", { class: "ne-cost " + (c.fits ? "fits" : "over"), title: c.fits ? "fits the real-time budget" : "over the real-time budget (step time or memory)",
        text: " ≈ " + fmt(c.step_ms, 3) + " ms/step · " + bytesText(c.memory_bytes) }) : null;
      box.appendChild(el("label", { class: "ne-level", title: l.description }, [r, " " + l.level + " · " + l.name,
        l.executable ? cost : el("span", { class: "ne-badge", style: "color:" + SIZ, text: " " + l.status })]));
    });
    return box;
  }

  function sonataPanel(e) {
    var s = st.son;
    if (s.path !== e.path) {
      s.path = e.path; s.converted = null; s.pops = null; s.stats = []; s.cells = null; s.species = e.species || ""; s.ladder = null;
    }
    loadSonataMeta();
    var box = el("div", { class: "ne-detail" });
    box.appendChild(el("h4", { text: "Convert to an AARNN network" }));
    if (!s.ladder) box.appendChild(el("div", { class: "ne-hint", text: "Estimating each level's cost…" }));
    if (s.ladder) {
      var auto = el("input", { type: "checkbox" });
      auto.checked = s.auto;
      auto.addEventListener("change", function () { s.auto = auto.checked; render(); });
      var b = s.ladder.budget;
      box.appendChild(el("label", { title: b.cores + " cores, " + fmt(b.memory_bytes / 1e9, 2) + " GB, " + fmt(b.target_step_ms, 2) + " ms per step target" },
        [auto, " Fidelity: automatic, from this server's resources"]));
      var L = s.ladder;
      if (L.auto) box.appendChild(el("div", { class: "ne-status", text: "Auto picks depth " + L.auto.depth + " at morphological level " + L.auto.morph + ": " + L.auto.reason }));
      if (L.size_basis) box.appendChild(el("div", { class: "ne-hint", text: L.size_basis }));
      else if (s.ladderLoading) box.appendChild(el("div", { class: "ne-hint", text: "Estimating each level's cost…" }));
      // Costs against the pair auto would run, or the chosen one.
      var curD = s.auto && L.auto ? L.auto.depth : s.depth;
      var curM = s.auto && L.auto ? L.auto.morph : s.morph;
      box.appendChild(el("div", { class: "ne-grid2" }, [
        el("div", {}, [el("div", { class: "ne-block-title", text: "Dynamics depth" }), levelList(L.depth, s.depth, function (v) { s.depth = v; render(); }, s.auto,
          function (d) { return levelCost(L, d, curM); })]),
        el("div", {}, [el("div", { class: "ne-block-title", text: "Morphological level" }), levelList(L.morph, s.morph, function (v) { s.morph = v; render(); }, s.auto,
          function (m) { return levelCost(L, Math.min(curD, L.depth_executable_max), m); })])
      ]));
    }
    var nodeSet = el("input", { class: "ne-input", placeholder: "Node set (all simulated cells)", value: s.nodeSet });
    nodeSet.addEventListener("change", function () { s.nodeSet = nodeSet.value; render(); });
    var maxCells = el("input", { class: "ne-input ne-number", value: String(s.maxCells), title: "Most cells (0 = no cap)" });
    maxCells.addEventListener("change", function () { s.maxCells = Math.max(0, Math.round(Number(maxCells.value) || 0)); render(); });
    var morphs = el("input", { type: "checkbox" });
    morphs.checked = s.morphologies;
    morphs.addEventListener("change", function () { s.morphologies = morphs.checked; });
    var species = el("input", { class: "ne-input", placeholder: "Species", value: s.species });
    species.addEventListener("change", function () { s.species = species.value; });
    var body = select([["", "No body (circuit's own node sets)"]].concat((s.bodies || []).map(function (id) { return [id, "Body: " + id]; })), s.body,
      function (v) { s.body = v; }, "body");
    body.title = "The body's ordered sensors and motors become the network's input and output layers, labelled with the body's channel names, so Embody binds them by name";
    box.appendChild(el("div", { class: "fpv-toolbar" }, [nodeSet, maxCells, el("label", {}, [morphs, " morphologies"]), species, body]));
    var converting = !!st.jobs.convert;
    box.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn small", type: "button", text: "Convert", disabled: converting, onclick: function () {
        var opts = {
          fidelity: s.auto ? { mode: "auto" } : { mode: "fixed", depth: s.depth, morph: s.morph },
          node_set: s.nodeSet || null, max_cells: s.maxCells > 0 ? s.maxCells : null,
          morphologies: s.morphologies, body: s.body || null, species: s.species || null
        };
        var path = e.path;
        startJob("convert", "/api/neuro/sonata/convert", { path: path, options: opts }, "Converting " + e.name).then(function (r) {
          if (st.son.path === path) st.son.converted = r;
          loadLibrary(false).catch(function () {});
        }).catch(function () {});
      } })
    ]));
    if (st.jobs.convert) box.appendChild(jobRow("convert"));
    var c = s.converted;
    if (c) {
      box.appendChild(el("div", { class: "ne-status", text: c.summary }));
      box.appendChild(el("div", { class: "ne-hint", text: "Saved in the library as " + c.path }));
      var cb = cellBindingOfReport(c.digest && c.digest.body_binding);
      if (cb) {
        var undriven = cb.outputs > 0 && cb.outputs_matched === 0;
        box.appendChild(el("div", { class: "ne-status" + (undriven ? " warn" : ""), text: "Body " + cb.profile + ": cells bound to " + cb.inputs_matched + " of " + cb.inputs +
          " sensor channels and " + cb.outputs_matched + " of " + cb.outputs + " motor channels" + (undriven ? "; no motor channel has a cell behind it, so the body will not move" : "") }));
        if (cb.unmatched_inputs.length) box.appendChild(el("div", { class: "ne-hint", text: "Silent sensor channels: " + cb.unmatched_inputs.join(", ") }));
        if (cb.unmatched_outputs.length) box.appendChild(el("div", { class: "ne-hint", text: "Undriven motors: " + cb.unmatched_outputs.join(", ") }));
      }
      box.appendChild(el("div", { class: "fpv-toolbar" }, [
        el("button", { class: "btn small", type: "button", text: "Analyse", onclick: function () { st.an.source = "library"; st.an.path = c.path; setTab("analytics"); runAnalytics(); } }),
        el("button", { class: "btn small", type: "button", text: "Embody…", onclick: function () { openEmbody(e.name + " (converted)", { kind: "library", path: c.path }, c.body); } }),
        el("button", { class: "btn small", type: "button", text: "Ion channels", onclick: function () { loadChannels({ kind: "network", source: { kind: "library", path: c.path } }, "network " + c.path); setTab("channels"); } })
      ]));
      box.appendChild(el("details", {}, [el("summary", { text: "Conversion report" }), el("pre", { class: "ne-pre", text: JSON.stringify(c.digest, null, 2) })]));
    }
    // Connectivity streamed at bounded memory.
    var edges = el("details", { open: !!s.pops }, [el("summary", { text: "Connectivity, streamed at bounded memory" })]);
    var cols = el("input", { class: "ne-input", value: s.columns, title: "Edge columns to summarise" });
    cols.addEventListener("change", function () { s.columns = cols.value; });
    edges.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn small", type: "button", text: "List edge populations", onclick: function () {
        busy(api("/api/neuro/sonata/edges", { path: e.path }), "Reading edge populations").then(function (d) { s.pops = d.populations; render(); }).catch(function () {});
      } }), cols]));
    if (s.pops) {
      edges.appendChild(table(["Population", "Source → target", "Rows", ""], s.pops.map(function (p) {
        return [p.name, (p.source || "?") + " → " + (p.target || "?"), p.rows,
          el("button", { class: "btn ghost small", type: "button", text: "Stream statistics", disabled: !!st.jobs.edges, onclick: function () {
            var columns = s.columns.split(/[,\s]+/).filter(Boolean);
            startJob("edges", "/api/neuro/sonata/edge-stats", { path: e.path, population: p.name, columns: columns }, "Streaming " + p.name).then(function (r) {
              s.stats = s.stats.filter(function (x) { return x.population !== r.population; }).concat([r]);
              render();
            }).catch(function () {});
          } })];
      })));
    }
    if (st.jobs.edges) edges.appendChild(jobRow("edges"));
    s.stats.forEach(function (x) {
      var rows = [
        ["Source → target", (x.source || "?") + " → " + (x.target || "?")],
        ["Rows / synapses", x.rows + " / " + x.synapses],
        ["Connections", fmt(x.connections, 6) + " (" + x.connections_basis + ")"],
        ["Excitatory / inhibitory rows", x.excitatory_rows + " / " + x.inhibitory_rows]
      ];
      Object.keys(x.columns || {}).forEach(function (k) {
        var m = x.columns[k];
        rows.push([k, "n " + m.n + " · mean " + fmt(m.n ? m.sum / m.n : NaN, 4) + " · min " + fmt(m.min, 4) + " · max " + fmt(m.max, 4)]);
      });
      rows.push(["Highest in-degree", (x.top_in_degree || []).slice(0, 5).map(function (p) { return p[0] + " (" + p[1] + ")"; }).join(", ")]);
      rows.push(["Highest out-degree", (x.top_out_degree || []).slice(0, 5).map(function (p) { return p[0] + " (" + p[1] + ")"; }).join(", ")]);
      edges.appendChild(el("div", { class: "ne-block-title", text: x.population + " · " + fmt(x.seconds, 3) + " s" }));
      edges.appendChild(table(["Statistic", "Value"], rows));
    });
    box.appendChild(edges);
    // Cells: stored morphologies and ion channels.
    var cells = el("details", { open: !!s.cells }, [el("summary", { text: "Cells: stored morphologies and ion channels" })]);
    cells.appendChild(el("button", { class: "btn small", type: "button", text: "Read cells (no edges)", disabled: !!st.jobs.cells, onclick: function () {
      var path = e.path;
      startJob("cells", "/api/neuro/sonata/cells", { path: path }, "Reading cells of " + e.name).then(function (r) {
        if (st.son.path === path) st.son.cells = r;
        st.ch.source = "SONATA circuit " + path; st.ch.report = r.channels; st.ch.model = null;
        render();
      }).catch(function () {});
    } }));
    if (st.jobs.cells) cells.appendChild(jobRow("cells"));
    if (s.cells) {
      cells.appendChild(el("div", { class: "ne-hint", text: s.cells.morphologies_total + " stored morphologies · " + s.cells.channels.mechanisms.length + " channel mechanisms · " +
        s.cells.channels.models.length + " cell models" }));
      cells.appendChild(el("button", { class: "btn ghost small", type: "button", text: "Open the ion-channel explorer", onclick: function () { setTab("channels"); } }));
      cells.appendChild(table(["Morphology", "Format", "Topology", "Sections", "Max path (µm)", "Soma r (µm)", ""], s.cells.morphologies.slice(0, 400).map(function (r) {
        var open = function (slot) {
          return el("button", { class: "btn ghost small", type: "button", text: slot.toUpperCase(), onclick: function () {
            busy(api("/api/neuro/sonata/morphology", { path: e.path, name: r.name, species: s.species || null }), "Opening " + r.name).then(function (rep) {
              st.morph[slot] = { cell: null, report: rep };
              st.morph.rows = null;
              setTab("morphology");
            }).catch(function () {});
          } });
        };
        return [r.name, r.format, r.topology || "?", r.metrics.sections, fmt(r.metrics.max_path_distance_um, 4), fmt(r.metrics.soma_radius_um, 3),
          el("span", {}, [open("a"), open("b")])];
      })));
    }
    box.appendChild(cells);
    return box;
  }

  // ------------------------------------------------------------ atlas

  function atlasPanel() {
    var a = st.atlas;
    var box = el("details", { class: "ne-atlas", open: !!a.node }, [el("summary", { text: "Atlas" + (a.node ? ": " + a.node.name : "") })]);
    if (!a.tree && !a.loading && st.lib.total) {
      a.loading = true;
      api("/api/neuro/atlas").then(function (d) { a.tree = d.atlas; }).catch(function () {}).then(function () { a.loading = false; if (st.tab === "library") render(); });
    }
    if (!a.tree) { box.appendChild(el("div", { class: "ne-hint", text: a.loading ? "Building the region tree…" : "Scan the library first." })); return box; }
    box.appendChild(el("div", { class: "ne-hint", text: "Regions from " + a.tree.source }));
    if (a.node) box.appendChild(el("button", { class: "btn ghost small", type: "button", text: "Clear region filter", onclick: function () { a.node = null; a.ids = null; render(); } }));
    var pick = function (n) {
      busy(api("/api/neuro/atlas?node=" + encodeURIComponent(n.id)), "Filtering by " + n.name).then(function (d) {
        a.node = n; a.ids = d.entries || []; render();
      }).catch(function () {});
    };
    var node = function (i) {
      var n = a.tree.nodes[i];
      if (!n.entries) return null;
      var label = n.name + (n.acronym ? " (" + n.acronym + ")" : "") + " · " + n.entries + " entries" + (n.cells ? " · " + n.cells + " cells" : "");
      var btn = el("button", { type: "button", class: "ne-list-item" + (a.node && a.node.id === n.id ? " active" : ""), text: label, onclick: function () { pick(n); } });
      var kids = n.children.map(node).filter(Boolean);
      if (!kids.length) return btn;
      return el("details", { open: n.depth === 0 }, [el("summary", {}, [btn])].concat(kids));
    };
    var tree = el("div", { class: "ne-atlas-tree" });
    a.tree.roots.forEach(function (r) { var x = node(r); if (x) tree.appendChild(x); });
    box.appendChild(tree);
    return box;
  }

  // ------------------------------------------------------------ ion channels

  var SEVERITY_COLOUR = { missing: SERIES[7], warning: SIZ, info: MUTED };

  function loadChannels(source, label) {
    busy(api("/api/neuro/channels", { source: source }), "Reading ion channels").then(function (d) {
      st.ch.source = d.source || label; st.ch.report = d.report; st.ch.model = null;
      if (st.tab === "channels") render();
    }).catch(function () {});
  }

  function renderChannels(body) {
    body.appendChild(el("div", { class: "ne-hint", text: "Ion-channel mechanisms of a circuit: which mechanisms each cell model inserts in which section lists, their NMODL parameters and units, the ions they read and write, and what is missing." }));
    var nets = st.lib.entries.filter(function (e) { return e.kind === "network" && e.path; });
    var bar = el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn small", type: "button", text: "Index the library's NMODL files", onclick: function () { loadChannels({ kind: "mod_files" }, "library NMODL files"); } }),
      el("button", { class: "btn small", type: "button", text: "Workspace network", onclick: function () {
        var src = workspaceSource();
        if (!src) { status("Select a workspace first.", true); return; }
        loadChannels({ kind: "network", source: src }, "workspace network");
      } })
    ]);
    if (nets.length) bar.appendChild(select([["", "Library network…"]].concat(nets.map(function (e) { return [e.path, e.name]; })), "", function (v) {
      if (v) loadChannels({ kind: "network", source: { kind: "library", path: v } }, "network " + v);
    }, "library network"));
    body.appendChild(bar);
    var rep = st.ch.report;
    if (!rep) {
      body.appendChild(el("div", { class: "ne-hint", text: "Load a converted network, index the library's .mod files, or read a SONATA circuit's cells from the Model library." }));
      return;
    }
    body.appendChild(el("div", { class: "fpv-toolbar" }, [el("strong", { text: st.ch.source || "" }),
      el("span", { class: "ne-hint", text: rep.mechanisms.length + " mechanisms · " + rep.models.length + " cell models · " + rep.cells_with_channels + " cells with channels" })]));
    body.appendChild(el("div", { class: "ne-status warn", text: rep.execution }));
    if (rep.conditions && rep.conditions.length) body.appendChild(el("div", { class: "ne-hint", text: rep.conditions.map(function (c) { return c[0] + " = " + fmt(c[1], 4) + " " + c[2]; }).join(" · ") }));
    if (rep.warnings && rep.warnings.length) {
      body.appendChild(el("details", { open: true }, [el("summary", { text: "Warnings (" + rep.warnings.length + ")" }),
        table(["Severity", "Subject", "Warning"], rep.warnings.map(function (w) {
          return [el("span", { text: w.severity, style: "color:" + (SEVERITY_COLOUR[w.severity] || INK) }), w.subject, w.text];
        }))]));
    }
    var cols = el("div", { class: "ne-split" });
    var list = el("div", { class: "ne-list" });
    rep.models.forEach(function (m) {
      list.appendChild(el("button", { type: "button", class: "ne-list-item" + (st.ch.model === m.key ? " active" : ""), onclick: function () { st.ch.model = m.key; render(); } }, [
        el("div", { class: "ne-list-name", text: m.template || m.key }),
        el("div", { class: "ne-hint", text: m.cells + " cells · " + m.format + (m.missing.length ? " · missing mechanisms" : "") })
      ]));
    });
    cols.appendChild(list);
    var d = el("div", { class: "ne-detail" });
    var m = rep.models.filter(function (x) { return x.key === st.ch.model; })[0];
    if (m) {
      d.appendChild(el("h3", { text: m.template || m.key }));
      d.appendChild(el("div", { class: "ne-hint", text: "format " + m.format + " · " + m.cells + " cells (" +
        Object.keys(m.cells_by_population).map(function (p) { return p + ": " + m.cells_by_population[p]; }).join(", ") + ")" +
        (m.celsius !== null && m.celsius !== undefined ? " · " + m.celsius + " °C" : "") + (m.v_init !== null && m.v_init !== undefined ? " · v_init " + m.v_init + " mV" : "") }));
      var ions = Object.keys(m.ions || {});
      if (ions.length) d.appendChild(el("div", { class: "ne-hint", text: ions.map(function (i) { return i + ": read by " + m.ions[i][0].join("/") + ", written by " + m.ions[i][1].join("/"); }).join(" · ") }));
      m.missing.forEach(function (x) { d.appendChild(el("div", { class: "ne-status error", text: "missing: " + x })); });
      d.appendChild(table(["Section list", "Mechanisms", "Parameters"], m.section_lists.map(function (s) {
        return [s.section_list, s.mechanisms.join(", "), s.parameters.concat(s.reversal).map(function (p) {
          var v = p.value !== null && p.value !== undefined ? fmt(p.value, 5) : (p.expression || "");
          return p.name + " = " + v + (p.unit ? " " + p.unit : "");
        }).join("; ")];
      })));
    } else {
      d.appendChild(el("div", { class: "ne-hint", text: "Select a cell model for its section lists and parameters." }));
    }
    var filter = el("input", { class: "ne-input", type: "search", placeholder: "Filter mechanisms", value: st.ch.filter });
    filter.addEventListener("change", function () { st.ch.filter = filter.value; render(); });
    d.appendChild(el("div", { class: "fpv-toolbar" }, [el("strong", { text: "Mechanisms" }), filter]));
    var f = st.ch.filter.toLowerCase();
    rep.mechanisms.filter(function (x) {
      return !f || x.name.toLowerCase().indexOf(f) >= 0 || x.used_by.some(function (u) { return u.toLowerCase().indexOf(f) >= 0; });
    }).forEach(function (x) {
      var rows = (x.parameters || []).map(function (p) { return [p.name, fmt(p.value, 5), p.unit || ""]; });
      var det = el("details", {}, [el("summary", { text: x.name + " · " + x.kind + " · " + x.cells + " cells" + (x.verbatim ? " · VERBATIM" : "") })]);
      if (x.title) det.appendChild(el("div", { class: "ne-hint", text: x.title }));
      det.appendChild(el("div", { class: "ne-hint", text: "file " + x.file }));
      if (x.ions.length) det.appendChild(el("div", { class: "ne-hint", text: x.ions.map(function (i) {
        return i.ion + ": reads " + ((i.read || []).join(",") || "–") + " writes " + ((i.write || []).join(",") || "–") + (i.valence !== null && i.valence !== undefined ? " (valence " + i.valence + ")" : "");
      }).join(" · ") }));
      if (x.nonspecific_currents.length) det.appendChild(el("div", { class: "ne-hint", text: "nonspecific currents: " + x.nonspecific_currents.join(", ") }));
      if (rows.length) det.appendChild(table(["Parameter", "Value", "Unit"], rows));
      if (x.used_by.length) det.appendChild(el("div", { class: "ne-hint", text: "used by " + x.used_by.join(", ") }));
      d.appendChild(det);
    });
    cols.appendChild(d);
    body.appendChild(cols);
  }

  // ------------------------------------------------------------ campaigns

  function loadCampaignForm() {
    if (st.camp.schema) return Promise.resolve();
    return api("/api/neuro/forms/campaign").then(function (d) {
      st.camp.schema = d.schema;
      st.camp.values = d.defaults;
      st.camp.metrics = d.metrics || [];
      st.camp.maxCoordinates = d.max_coordinates || 256;
    });
  }

  function campaignAxes(fs) {
    var out = [];
    activeFields(fs, fs.values).forEach(function (bf) {
      var v = (fs.values[bf[0].key] || {})[bf[1].key];
      if (bf[1].scannable && Array.isArray(v) && v.length > 1) out.push(v.length);
    });
    return out;
  }

  function campaignSeries(r, metric, x, by) {
    var groups = {};
    var order = [];
    r.rows.forEach(function (row) {
      var y = row.metrics[metric];
      if (row.at[x] === undefined || y === undefined || y === null) return;
      var key = by >= 0 && by !== x && row.at[by] !== undefined ? r.axes[by].title + " " + fmt(row.at[by], 4) : r.metric === metric ? (r.name || "campaign") : metric;
      if (!groups[key]) { groups[key] = []; order.push(key); }
      groups[key].push([row.at[x], y]);
    });
    return order.map(function (k) { return { label: k, points: groups[k].sort(function (a, b) { return a[0] - b[0]; }) }; });
  }

  function xyPlot(title, series) {
    var box = el("div", { class: "ne-chart" }, [el("div", { class: "ne-chart-title", text: title })]);
    var c = canvas(560, 240);
    var pad = { l: 48, r: 130, t: 8, b: 22 };
    var x0 = Infinity, x1 = -Infinity, y0 = Infinity, y1 = -Infinity;
    series.forEach(function (s) { s.points.forEach(function (p) { x0 = Math.min(x0, p[0]); x1 = Math.max(x1, p[0]); y0 = Math.min(y0, p[1]); y1 = Math.max(y1, p[1]); }); });
    if (!isFinite(x0)) { box.appendChild(el("div", { class: "ne-hint", text: "no values" })); return box; }
    if (x1 - x0 < 1e-12) x1 = x0 + 1;
    if (y1 - y0 < 1e-12) { y1 += 1; y0 -= 1; }
    var X = function (x) { return pad.l + (c.w - pad.l - pad.r) * (x - x0) / (x1 - x0); };
    var Y = function (y) { return c.h - pad.b - (c.h - pad.t - pad.b) * (y - y0) / (y1 - y0); };
    var ctx = c.ctx;
    ctx.strokeStyle = GRID; ctx.lineWidth = 1;
    ctx.beginPath(); ctx.moveTo(pad.l, c.h - pad.b + 0.5); ctx.lineTo(c.w - pad.r, c.h - pad.b + 0.5); ctx.stroke();
    ctx.fillStyle = MUTED; ctx.font = "10px sans-serif";
    ctx.fillText(fmt(y1, 4), 2, pad.t + 8); ctx.fillText(fmt(y0, 4), 2, c.h - pad.b);
    ctx.fillText(fmt(x0, 4), pad.l, c.h - 6);
    var t1 = fmt(x1, 4);
    ctx.fillText(t1, c.w - pad.r - ctx.measureText(t1).width, c.h - 6);
    series.forEach(function (s, i) {
      var col = SERIES[i % SERIES.length];
      ctx.strokeStyle = col; ctx.fillStyle = col; ctx.lineWidth = 2;
      ctx.beginPath();
      s.points.forEach(function (p, k) { if (k) ctx.lineTo(X(p[0]), Y(p[1])); else ctx.moveTo(X(p[0]), Y(p[1])); });
      ctx.stroke();
      s.points.forEach(function (p) { ctx.beginPath(); ctx.arc(X(p[0]), Y(p[1]), 3, 0, Math.PI * 2); ctx.fill(); });
      var last = s.points[s.points.length - 1];
      if (last) { ctx.font = "11px sans-serif"; ctx.fillText(s.label.slice(0, 22), c.w - pad.r + 6, Y(last[1]) + 4); }
    });
    c.node.addEventListener("mousemove", function (ev) {
      var rect = c.node.getBoundingClientRect();
      var mx = ev.clientX - rect.left, my = ev.clientY - rect.top;
      var best = null;
      series.forEach(function (s) { s.points.forEach(function (p) {
        var d = Math.hypot(X(p[0]) - mx, Y(p[1]) - my);
        if (!best || d < best[0]) best = [d, s.label, p];
      }); });
      if (best && best[0] < 10) showTip(ev, [best[1], "x " + fmt(best[2][0], 4) + " · y " + fmt(best[2][1], 4)]); else hideTip();
    });
    c.node.addEventListener("mouseleave", hideTip);
    box.appendChild(c.node);
    return box;
  }

  function renderCampaigns(body) {
    var fs = st.camp;
    if (!fs.schema) {
      body.appendChild(el("div", { class: "ne-hint", text: "Loading the campaign form…" }));
      loadCampaignForm().then(render).catch(function (e) { status("Campaign form: " + e.message, true); });
      return;
    }
    var cols = el("div", { class: "ne-grid2" });
    var left = el("div");
    left.appendChild(el("div", { class: "ne-hint", text: "Cell: " + st.sn.cellLabel + " (" + st.sn.model + " " + st.sn.preset + "; choose it on the Single-neuron tab). " +
      "Comma-separated lists in numeric fields become scan axes: grid runs every combination, coupled runs the i-th values together." }));
    renderProposal(left, fs);
    renderForm(left, fs);
    var mode = (fs.values.campaign || {}).mode || "grid";
    var axes = campaignAxes(fs);
    var n = mode === "coupled" ? Math.max.apply(null, axes.concat([1])) : coordinateCount(fs, fs.values);
    left.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn", type: "button", text: "Run campaign (" + n + " coordinates)", disabled: !!st.jobs.campaign || n > fs.maxCoordinates, onclick: function () {
        var req = { cell: st.sn.cell, form: fs.values, species: st.sn.species || null, model: st.sn.model, preset: st.sn.preset };
        startJob("campaign", "/api/neuro/campaigns", req, "Campaign").then(function (r) {
          fs.result = r; fs.x = 0; fs.by = r.axes.length > 1 ? 1 : -1; fs.metric = r.metric; render();
        }).catch(function () {});
      } }),
      el("button", { class: "btn ghost small", type: "button", text: "Defaults", onclick: function () { fs.schema = null; fs.proposal = null; render(); } }),
      n > fs.maxCoordinates ? el("span", { class: "ne-status error", text: n + " coordinates; at most " + fs.maxCoordinates }) : null
    ]));
    if (st.jobs.campaign) left.appendChild(jobRow("campaign"));
    cols.appendChild(left);
    var right = el("div");
    var r = fs.result;
    if (!r) {
      right.appendChild(el("div", { class: "ne-hint", text: "A campaign runs the single-neuron protocol at every coordinate of its scan axes as a background job and plots one feature against the axes. Cancelling keeps the coordinates already run." }));
    } else {
      var metricTitle = (fs.metrics.filter(function (m) { return m.key === fs.metric; })[0] || { title: fs.metric }).title;
      right.appendChild(el("div", { class: "fpv-toolbar" }, [
        el("strong", { text: r.name }),
        el("span", { class: "ne-hint", text: r.cell + " · " + r.rows.length + " coordinates · " + r.mode + " · " + fmt(r.wall_ms / 1000, 3) + " s" + (r.cancelled ? " · cancelled" : "") }),
        el("button", { class: "btn ghost small", type: "button", text: "CSV", onclick: function () { downloadCampaign(r); } })
      ]));
      var bar = el("div", { class: "fpv-toolbar" }, [
        select(fs.metrics.map(function (m) { return [m.key, m.title]; }), fs.metric, function (v) { fs.metric = v; render(); }, "feature")
      ]);
      if (r.axes.length) {
        bar.appendChild(select(r.axes.map(function (a, i) { return [i, "against " + a.title + (a.unit ? " (" + a.unit + ")" : "")]; }), fs.x, function (v) { fs.x = Number(v); render(); }, "x axis"));
        if (r.axes.length > 1 && r.mode === "grid") {
          bar.appendChild(select([[-1, "one line"]].concat(r.axes.map(function (a, i) { return [i, "one line per " + a.title]; })), fs.by, function (v) { fs.by = Number(v); render(); }, "series"));
        }
      }
      right.appendChild(bar);
      if (r.axes.length) {
        var ax = r.axes[Math.min(fs.x, r.axes.length - 1)];
        right.appendChild(xyPlot(metricTitle + " against " + ax.title + (ax.unit ? " (" + ax.unit + ")" : ""), campaignSeries(r, fs.metric, Math.min(fs.x, r.axes.length - 1), fs.by)));
      }
      right.appendChild(table(["#", "Coordinate", metricTitle, "Sweeps", ""], r.rows.map(function (row) {
        var v = row.error ? el("span", { class: "ne-status error", text: row.error }) : fmt(row.metrics[fs.metric], 4);
        return [row.index, row.label, v, row.sweeps, el("button", { class: "btn ghost small", type: "button", text: "Open", title: "Open this coordinate in the single-neuron form", onclick: function () {
          loadForm().then(function () {
            var vals = JSON.parse(JSON.stringify(fs.values));
            delete vals.campaign;
            r.axes.forEach(function (a, i) { vals[a.block] = vals[a.block] || {}; vals[a.block][a.key] = row.at[i]; });
            st.sn.values = vals;
            setTab("single");
          }).catch(function () {});
        } })];
      })));
    }
    cols.appendChild(right);
    body.appendChild(cols);
  }

  function downloadCampaign(r) {
    var head = ["index", "label"].concat(r.axes.map(function (a) { return a.block + "." + a.key; }));
    var keys = {};
    r.rows.forEach(function (row) { Object.keys(row.metrics).forEach(function (k) { keys[k] = true; }); });
    var mk = Object.keys(keys).sort();
    var lines = [head.concat(mk).concat(["error"]).join(",")];
    r.rows.forEach(function (row) {
      lines.push([row.index, '"' + String(row.label).replace(/"/g, "'") + '"'].concat(row.at).concat(mk.map(function (k) {
        var v = row.metrics[k]; return v === undefined || v === null ? "" : v;
      })).concat(['"' + String(row.error || "").replace(/"/g, "'") + '"']).join(","));
    });
    var a = el("a", { href: URL.createObjectURL(new Blob([lines.join("\n")], { type: "text/csv" })), download: (r.name || "campaign") + ".csv" });
    document.body.appendChild(a);
    a.click();
    setTimeout(function () { URL.revokeObjectURL(a.href); a.remove(); }, 1000);
  }

  // ------------------------------------------------------------ synapses

  function placementSummary(p) {
    var box = el("div", { class: "ne-legend" }, [el("span", { text: p.synapses.length + " synapses:" })]);
    p.groups.forEach(function (g, i) {
      box.appendChild(el("span", { class: "ne-swatch", style: "background:" + SERIES[(i + 3) % SERIES.length] }));
      box.appendChild(el("span", { text: g[0] + " (" + g[1] + ") " + g[3] + "/" + g[2] }));
    });
    (p.notes || []).forEach(function (n) { box.appendChild(el("div", { class: "ne-hint", text: n })); });
    return box;
  }

  function renderPlacement(left) {
    var syn = (st.sn.values || {}).synapses;
    if (!syn || !syn.variant || syn.variant === "none") return;
    var box = el("details", { open: !!st.sn.placement }, [el("summary", { text: "Synapse placement" })]);
    box.appendChild(el("button", { class: "btn small", type: "button", text: "Place on the cell", onclick: function () {
      busy(api("/api/neuro/synapses/place", { cell: st.sn.cell, form: st.sn.values, species: st.sn.species || null }), "Placing synapses").then(function (d) {
        st.sn.placement = d; render();
      }).catch(function () {});
    } }));
    var pl = st.sn.placement;
    if (pl) {
      box.appendChild(placementSummary(pl.placement));
      box.appendChild(morphView(pl.morphology, pl.placement.synapses.map(function (s) {
        return { xyz: s.xyz, colour: SERIES[(s.group + 3) % SERIES.length] };
      })));
    }
    left.appendChild(box);
  }

  // ------------------------------------------------------------ embody launch

  var REFUSAL = {
    freenove_hexapod: "Requires local arming on the robot: arming happens only on the robot itself (owner decision D2). The real-robot bridge is in progress.",
    unreal: "Launching into this engine is not available yet.",
    unity: "Launching into this engine is not available yet.",
    isaac: "Launching into this engine is not available yet."
  };

  function renderLaunch(box, e, c) {
    var section = el("div", { class: "ne-launch" }, [el("strong", { text: "Launch" })]);
    if (REFUSAL[e.engine]) {
      section.appendChild(el("div", { class: "fpv-toolbar" }, [
        el("button", { class: "btn small", type: "button", text: "Launch with this network", disabled: true }),
        el("span", { class: "ne-status warn", text: REFUSAL[e.engine] })
      ]));
      box.appendChild(section);
      return;
    }
    if (!e.form) {
      e.form = { schema: null, values: null, proposal: null, proposalError: null, hidden: ["body", "engine", "mode"] };
      api("/api/neuro/forms/embody").then(function (d) {
        e.form.schema = d.schema; e.form.values = d.defaults; e.form.maxSteps = d.max_steps;
        e.form.values.embody.mode = "lockstep";
        if (!e.form.values.embody.steps) e.form.values.embody.steps = 5000;
        if (st.embody === e) render();
      }).catch(function () {});
    }
    var fs = e.form;
    if (fs.schema) {
      fs.values.embody.body = e.body;
      fs.values.embody.engine = e.engine;
      fs.onAccept = function () {
        var v = fs.values.embody;
        if (v.body && v.body !== e.body) { e.body = v.body; runBindingCheck(); }
        if (v.engine && v.engine !== e.engine) { e.engine = v.engine; runBindingCheck(); }
      };
      renderProposal(section, fs);
      renderForm(section, fs);
      section.appendChild(el("div", { class: "ne-hint", text: "The web runs the body headless in lock-step with a step budget (at most " + fs.maxSteps + " steps of 2 ms); the co-view shows the robot and the brain at the same step." }));
    }
    var why = !e.source ? "Convert the circuit first (with a body), then Embody the converted network." :
      !c ? "Waiting for the binding check." : (!c.bindable || (c.problems || []).length) ? "The binding check does not pass." : null;
    section.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn small", type: "button", text: "Launch in " + e.engine, disabled: !!why || !fs.schema || e.launching, onclick: function () {
        e.launching = true;
        busy(api("/api/neuro/embody/launch", { source: e.source, form: fs.values }), "Launching").then(function (d) {
          addSession(d.session);
        }).catch(function () {}).then(function () { e.launching = false; render(); });
      } }),
      why ? el("span", { class: "ne-hint", text: why }) : null,
      c ? el("span", { class: "ne-hint", text: "Portability: " + c.portability }) : null
    ]));
    box.appendChild(section);
  }

  function addSession(status0) {
    var s = { id: status0.id, status: status0, frames: [], last: null, follow: true, at: 0, open: true, timer: null };
    st.sessions.push(s);
    var tick = function () {
      if (!s.open) return;
      var q = "/api/neuro/embody/sessions/" + encodeURIComponent(s.id) + "?max=500" + (s.last !== null ? "&after=" + s.last : "");
      api(q).then(function (d) {
        s.status = d.status;
        (d.frames || []).forEach(function (f) { s.frames.push(f); s.last = f.step; });
        if (s.frames.length > 4000) { var drop = s.frames.length - 4000; s.frames.splice(0, drop); s.at = Math.max(0, s.at - drop); }
        if (s.follow) s.at = Math.max(0, s.frames.length - 1);
        renderCoview();
        var done = d.status.phase === "finished" || d.status.phase === "failed";
        if (!done || (d.frames || []).length) s.timer = setTimeout(tick, 500);
      }).catch(function () { s.timer = setTimeout(tick, 2000); });
    };
    tick();
    renderCoview();
  }

  function renderCoview() {
    var host = clear(document.getElementById("ne-coview"));
    if (!host) return;
    st.sessions.filter(function (s) { return s.open; }).forEach(function (s) {
      var stt = s.status;
      var box = el("div", { class: "ne-proposal ne-coview-box" });
      box.appendChild(el("div", { class: "fpv-toolbar" }, [
        el("strong", { text: "Co-view: " + stt.body + " · " + stt.engine + " · " + stt.network }),
        el("span", { class: "ne-hint", text: stt.phase + " · " + stt.message + " · " + stt.frames_seen + " frames" }),
        stt.phase === "finished" || stt.phase === "failed" ? null : el("button", { class: "btn small", type: "button", text: "Stop", onclick: function () {
          api("/api/neuro/embody/sessions/" + encodeURIComponent(s.id) + "/stop", {}).catch(function () {});
        } }),
        el("button", { class: "btn ghost small", type: "button", text: "Close", onclick: function () {
          s.open = false; if (s.timer) clearTimeout(s.timer);
          if (stt.phase !== "finished" && stt.phase !== "failed") api("/api/neuro/embody/sessions/" + encodeURIComponent(s.id) + "/stop", {}).catch(function () {});
          renderCoview();
        } })
      ]));
      box.appendChild(el("div", { class: "ne-hint", text: "Portability: " + stt.portability }));
      if (!s.frames.length) {
        box.appendChild(el("div", { class: "ne-hint", text: "Waiting for the first traced frame…" }));
      } else {
        var at = Math.min(s.at, s.frames.length - 1);
        var slider = el("input", { type: "range", min: 0, max: s.frames.length - 1, value: at, class: "ne-range" });
        slider.addEventListener("input", function () { s.follow = false; s.at = Number(slider.value); renderCoview(); });
        var follow = el("input", { type: "checkbox" });
        follow.checked = s.follow;
        follow.addEventListener("change", function () { s.follow = follow.checked; renderCoview(); });
        var f = s.frames[at];
        box.appendChild(el("div", { class: "fpv-toolbar" }, [el("label", {}, [follow, " follow live"]), slider,
          el("span", { class: "ne-hint", text: "step " + f.step + " · t " + fmt(f.time_s, 4) + " s" + (f.applied_spikes !== null && f.applied_spikes !== undefined ? " · " + f.applied_spikes + " spikes applied" : "") })]));
        box.appendChild(el("div", { class: "ne-grid2" }, [robotCanvas(s.frames, at), brainPanel(s.frames, at)]));
      }
      host.appendChild(box);
    });
  }

  function robotCanvas(frames, at) {
    var wrap = el("div", {}, [el("div", { class: "ne-chart-title", text: "Robot (top and side views; root body path)" })]);
    var f = frames[at];
    var trail = [];
    for (var i = Math.max(0, at - 600); i <= at; i++) if (frames[i].bodies.length) trail.push(frames[i].bodies[0]);
    [[1, "top (x, y)"], [2, "side (x, z)"]].forEach(function (v) {
      var ax = v[0];
      var c = canvas(380, 160);
      var pts = f.bodies.concat(trail);
      var x0 = Infinity, x1 = -Infinity, y0 = Infinity, y1 = -Infinity;
      pts.forEach(function (p) { x0 = Math.min(x0, p[0]); x1 = Math.max(x1, p[0]); y0 = Math.min(y0, p[ax]); y1 = Math.max(y1, p[ax]); });
      if (ax === 2) y0 = Math.min(y0, 0);
      var span = Math.max(x1 - x0, y1 - y0, 0.2) * 1.15;
      var cx = (x0 + x1) / 2, cy = (y0 + y1) / 2;
      var sc = (Math.min(c.w, c.h) - 16) / span;
      var P = function (x, y) { return [c.w / 2 + (x - cx) * sc, c.h / 2 - (y - cy) * sc]; };
      var ctx = c.ctx;
      if (ax === 2) { var g = P(0, 0); ctx.strokeStyle = GRID; ctx.beginPath(); ctx.moveTo(0, g[1]); ctx.lineTo(c.w, g[1]); ctx.stroke(); }
      if (trail.length > 1) {
        ctx.strokeStyle = SERIES[0]; ctx.lineWidth = 1.5; ctx.beginPath();
        trail.forEach(function (p, k) { var q = P(p[0], p[ax]); if (k) ctx.lineTo(q[0], q[1]); else ctx.moveTo(q[0], q[1]); });
        ctx.stroke();
      }
      f.bodies.forEach(function (b, k) {
        var q = P(b[0], b[ax]);
        ctx.fillStyle = k === 0 ? SIZ : MUTED;
        ctx.beginPath(); ctx.arc(q[0], q[1], k === 0 ? 4.5 : 2.5, 0, Math.PI * 2); ctx.fill();
      });
      ctx.fillStyle = MUTED; ctx.font = "10px sans-serif";
      ctx.fillText(v[1] + " · " + fmt(span, 3) + " m across", 6, 12);
      wrap.appendChild(c.node);
    });
    return wrap;
  }

  function brainPanel(frames, at) {
    var f = frames[at];
    var wrap = el("div", {}, [el("div", { class: "ne-chart-title", text: "Brain: sensors in, motors out at this step" })]);
    var bars = function (title, vals, colour) {
      var n = vals.length;
      var c = canvas(380, Math.min(200, 14 + n * 6));
      var max = vals.reduce(function (m, v) { return Math.max(m, Math.abs(v)); }, 1e-9);
      var bh = Math.max(2, (c.h - 14) / Math.max(1, n));
      var ctx = c.ctx;
      vals.forEach(function (v, i) {
        ctx.fillStyle = v < 0 ? SERIES[1] : colour;
        ctx.fillRect(4, 14 + i * bh, Math.max(1, (c.w - 8) * Math.abs(v) / max), Math.max(1, bh - 1));
      });
      ctx.fillStyle = MUTED; ctx.font = "10px sans-serif";
      ctx.fillText(title + " (" + n + ") · max " + fmt(max, 3), 4, 10);
      c.node.addEventListener("mousemove", function (ev) {
        var rect = c.node.getBoundingClientRect();
        var i = Math.floor((ev.clientY - rect.top - 14) / bh);
        if (i < 0 || i >= n) { hideTip(); return; }
        showTip(ev, [title + " " + i, fmt(vals[i], 4)]);
      });
      c.node.addEventListener("mouseleave", hideTip);
      return c.node;
    };
    wrap.appendChild(bars("Sensors", f.sensors, SERIES[0]));
    wrap.appendChild(bars("Motors", f.motors, SERIES[2]));
    var series = frames.map(function (x) {
      return x.motors.length ? x.motors.reduce(function (s, m) { return s + Math.abs(m); }, 0) / x.motors.length : 0;
    });
    var c = canvas(380, 70);
    var hi = series.reduce(function (m, v) { return Math.max(m, v); }, 1e-9);
    var ctx = c.ctx;
    var X = function (i) { return 4 + (c.w - 8) * i / Math.max(1, series.length - 1); };
    var Y = function (v) { return c.h - 4 - (c.h - 18) * v / hi; };
    ctx.strokeStyle = SERIES[2]; ctx.lineWidth = 1.5; ctx.beginPath();
    series.forEach(function (v, i) { if (i) ctx.lineTo(X(i), Y(v)); else ctx.moveTo(X(i), Y(v)); });
    ctx.stroke();
    ctx.strokeStyle = SIZ; ctx.beginPath(); ctx.moveTo(X(at), 12); ctx.lineTo(X(at), c.h); ctx.stroke();
    ctx.fillStyle = MUTED; ctx.font = "10px sans-serif";
    ctx.fillText("mean motor output over the kept frames", 4, 10);
    wrap.appendChild(c.node);
    return wrap;
  }

  // ------------------------------------------------------------ public API

  window.NeuroExplorer = {
    // Called by setSurfaceTab when the Neuro Explorer surface is shown.
    show: function () {
      build();
      render();
      if (!st.lib.facets) loadLibrary(false).catch(function () {});
    },
    // The proposed-change hook: an assistant passes whole single-neuron
    // form values; the user sees a per-field diff over the form and
    // accepts or rejects each change. Nothing runs from here.
    // `form` is "single-neuron" (default), "campaign" or "embody".
    propose: function (values, form) {
      if (form === "campaign") {
        return loadCampaignForm().then(function () {
          return api("/api/neuro/forms/campaign/diff", { current: st.camp.values, proposed: values });
        }).then(function (d) {
          st.camp.proposal = d.changes.length ? d.changes : null;
          st.camp.proposalError = d.error || null;
          if (st.built) setTab("campaigns");
          return d;
        });
      }
      if (form === "embody") {
        if (!st.embody || !st.embody.form) return Promise.reject(new Error("open Embody first"));
        var fs = st.embody.form;
        return api("/api/neuro/forms/embody/diff", { current: fs.values, proposed: values }).then(function (d) {
          fs.proposal = d.changes.length ? d.changes : null;
          fs.proposalError = d.error || null;
          if (st.built) render();
          return d;
        });
      }
      return loadForm().then(function () {
        return api("/api/neuro/forms/single-neuron/diff", { current: st.sn.values, proposed: values });
      }).then(function (d) {
        st.sn.proposal = d.changes.length ? d.changes : null;
        st.sn.proposalError = d.error || null;
        if (st.built) setTab("single");
        return d;
      });
    },
    // Current form values (for an assistant to read before proposing).
    formValues: function (form) {
      var v = form === "campaign" ? st.camp.values : form === "embody" ? (st.embody && st.embody.form ? st.embody.form.values : null) : st.sn.values;
      return v ? JSON.parse(JSON.stringify(v)) : null;
    }
  };
})();
