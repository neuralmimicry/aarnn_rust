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
    ["single", "Single-neuron simulation"]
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
      busy: false
    }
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
    else renderSingle(body);
  }

  // ------------------------------------------------------------ embody

  // Put a network in a body: pick a body from the embodiment registry and
  // an engine (Webots, MuJoCo, Unreal, Unity, Isaac, the real hexapod). The
  // binding check matches channels by name and shows where each comes from.
  function openEmbody(name, source) {
    st.embody = { name: name, source: source || null, bodies: null, body: null, engine: "mujoco", check: null, checking: false };
    render();
    busy(api("/api/neuro/embodiments"), "Reading the embodiment registry").then(function (d) {
      if (!st.embody) return;
      st.embody.bodies = d.bodies || [];
      if (st.embody.bodies.length) st.embody.body = st.embody.bodies[0].body.id;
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
      ]));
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
    box.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn small", type: "button", text: "Launch with this network", disabled: true,
        title: "Planned: launch this network into the body on the chosen engine, with the network views and the robot view side by side in lock-step." })
    ]));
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
    st.lib.entries.forEach(function (e) {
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
    if (st.morph.a && st.morph.b) {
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

  function morphView(r) {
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

  function activeFields(values) {
    var out = [];
    st.sn.schema.blocks.forEach(function (b) {
      b.fields.forEach(function (f) { out.push([b, f]); });
      if (b.variants && b.variants.length) {
        var chosen = (values[b.key] || {}).variant;
        var v = b.variants.filter(function (x) { return x.key === chosen; })[0] || b.variants[0];
        v.fields.forEach(function (f) { out.push([b, f]); });
      }
    });
    return out;
  }

  function coordinateCount(values) {
    return activeFields(values).reduce(function (n, bf) {
      var v = (values[bf[0].key] || {})[bf[1].key];
      return bf[1].scannable && Array.isArray(v) ? n * Math.max(1, v.length) : n;
    }, 1);
  }

  function fieldInput(block, f) {
    var vals = st.sn.values[block.key] = st.sn.values[block.key] || {};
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

  function renderForm(body) {
    var schema = st.sn.schema;
    var groups = {};
    schema.blocks.slice().sort(function (a, b) { return a.group_order - b.group_order; }).forEach(function (b) {
      (groups[b.group] = groups[b.group] || []).push(b);
    });
    Object.keys(groups).forEach(function (g) {
      var section = el("fieldset", { class: "ne-fieldset" }, [el("legend", { text: g })]);
      groups[g].forEach(function (b) {
        section.appendChild(el("div", { class: "ne-block-title", text: b.title, title: b.description || null }));
        var vals = st.sn.values[b.key] = st.sn.values[b.key] || {};
        if (b.variants && b.variants.length) {
          section.appendChild(el("div", { class: "ne-field" }, [
            el("label", { text: "Protocol" }),
            select(b.variants.map(function (v) { return [v.key, v.title]; }), vals.variant || b.variants[0].key, function (x) { vals.variant = x; render(); }, b.title)
          ]));
        }
        activeFields(st.sn.values).filter(function (bf) { return bf[0].key === b.key; }).forEach(function (bf) {
          var f = bf[1];
          var changed = st.sn.proposal && st.sn.proposal.filter(function (c) { return c.block === b.key && c.key === f.key; })[0];
          section.appendChild(el("div", { class: "ne-field" + (changed ? " proposed" : ""), title: f.description || null }, [
            el("label", { text: f.title + (f.unit ? " (" + f.unit + ")" : "") + (f.scannable ? " ⋯" : "") }),
            fieldInput(b, f)
          ]));
        });
      });
      body.appendChild(section);
    });
  }

  function renderProposal(body) {
    var p = st.sn.proposal;
    if (!p) return;
    var box = el("div", { class: "ne-proposal" }, [el("strong", { text: "Proposed changes (" + p.length + ")" })]);
    if (st.sn.proposalError) box.appendChild(el("div", { class: "ne-status error", text: st.sn.proposalError }));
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
          st.sn.values[c.block] = st.sn.values[c.block] || {};
          st.sn.values[c.block][c.key] = c.to;
        });
        st.sn.proposal = null; render();
      } }),
      el("button", { class: "btn ghost small", type: "button", text: "Reject all", onclick: function () { st.sn.proposal = null; render(); } })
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
    renderProposal(left);
    renderForm(left);
    var n = coordinateCount(st.sn.values);
    left.appendChild(el("div", { class: "fpv-toolbar" }, [
      el("button", { class: "btn", type: "button", text: n > 1 ? "Run scan (" + n + " coordinates)" : "Run", disabled: st.sn.busy || n > st.sn.maxCoordinates, onclick: runSimulation }),
      el("button", { class: "btn ghost small", type: "button", text: "Defaults", onclick: function () { st.sn.schema = null; st.sn.proposal = null; render(); } }),
      n > st.sn.maxCoordinates ? el("span", { class: "ne-status error", text: n + " coordinates; at most " + st.sn.maxCoordinates + " per web request" }) : null
    ]));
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
    propose: function (values) {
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
    formValues: function () { return st.sn.values ? JSON.parse(JSON.stringify(st.sn.values)) : null; }
  };
})();
