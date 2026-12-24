// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
const targetContainer = document.getElementById("targets");
const targetTemplate = document.getElementById("target-row");
const input = document.getElementById("addr");
const addButton = document.getElementById("add");
const networkSelect = document.getElementById("network-select");
const nodeSelect = document.getElementById("node-select");
const fullTopologyToggle = document.getElementById("full-topology");
const edgeLimitInput = document.getElementById("edge-limit");
const edgeLimitValue = document.getElementById("edge-limit-value");
const weightThresholdInput = document.getElementById("weight-threshold");
const weightThresholdValue = document.getElementById("weight-threshold-value");
const edgeCountEl = document.getElementById("edge-count");
const networkView = document.querySelector(".network-view");
const layoutButtons = document.querySelectorAll(".layout-toggle");
const visualizationPolicy = window.AARNNVisualizationPolicy;
const visualizationStageInput = document.getElementById("visualization-stage");
const visualizationStageLabel = document.getElementById("visualization-stage-label");
const visualizationAutoInput = document.getElementById("visualization-auto");
const canvas = document.getElementById("network-canvas");
const ctx = canvas ? canvas.getContext("2d") : null;
const supportsCanvas2d = Boolean(canvas && ctx);
const scheduleMicrotask = typeof queueMicrotask === "function" ? queueMicrotask.bind(window) : callback => Promise.resolve().then(callback);
const supportsAbortController = typeof AbortController === "function";
const startStopBtn = document.getElementById("start-stop");
const repeatBtn = document.getElementById("repeat");
const resetBtn = document.getElementById("reset");
const newBtn = document.getElementById("new");
const controlNoteEl = document.getElementById("control-note");
const workspaceSelect = document.getElementById("workspace-select");
const workspaceUserInput = document.getElementById("workspace-user");
const workspaceNameInput = document.getElementById("workspace-name");
const workspaceRefreshBtn = document.getElementById("workspace-refresh");
const workspaceCreateBtn = document.getElementById("workspace-create");
const workspaceDeleteBtn = document.getElementById("workspace-delete");
const workspacePullBtn = document.getElementById("workspace-pull");
const workspacePushBtn = document.getElementById("workspace-push");
const workspaceStartBtn = document.getElementById("workspace-start");
const workspaceStopBtn = document.getElementById("workspace-stop");
const workspaceModeEl = document.getElementById("workspace-mode");
const workspaceStatusEl = document.getElementById("workspace-status");
const workspaceAutoscalerEl = document.getElementById("workspace-autoscaler");
const workspaceFeedbackEl = document.getElementById("workspace-feedback");
const cpuEl = document.getElementById("cpu");
const ramEl = document.getElementById("ram");
const tempEl = document.getElementById("temp");
const gpuEl = document.getElementById("gpu");
const gpuStatusEl = document.getElementById("gpu-status");
const neuronsEl = document.getElementById("neurons");
const hostNeuronsEl = document.getElementById("host-neurons");
const depthStatusEl = document.getElementById("aarnn-depth-status");
const capacityScoreEl = document.getElementById("capacity-score");
const gaRunningEl = document.getElementById("ga-running");
const gaPacingEl = document.getElementById("ga-pacing");
const gaRampEl = document.getElementById("ga-ramp");
const gaProgressEl = document.getElementById("ga-progress");
const gaBestEl = document.getElementById("ga-best");
const clusterGaEvalsEl = document.getElementById("cluster-ga-evals");
const stepTimeEl = document.getElementById("step-time");
const activeTargetEl = document.getElementById("active-target");
const nodesCountEl = document.getElementById("nodes-count");
const networksCountEl = document.getElementById("networks-count");
const clusterNodesEl = document.getElementById("cluster-nodes");
const clusterNetworksEl = document.getElementById("cluster-networks");
const modelSelector = document.getElementById("model-selector");
const learningSelector = document.getElementById("learning-selector");
const aarnnRandomness = document.getElementById("aarnn-randomness");
const aarnnRandomnessValue = document.getElementById("aarnn-randomness-value");
const aarnnDepth = document.getElementById("aarnn-depth");
const aarnnDepthValue = document.getElementById("aarnn-depth-value");
const useDelays = document.getElementById("use-delays");
const useMorphology = document.getElementById("use-morphology");
const useStp = document.getElementById("use-stp");
const useNeuromod = document.getElementById("use-neuromod");
const resetBioBtn = document.getElementById("reset-bio");
const evolution3d = document.getElementById("evolution-3d");
const growth3dInput = document.getElementById("growth-3d");
const showRegionLabelsInput = document.getElementById("show-region-labels");
const clumpingDesign = document.getElementById("clumping-design");
const growthIoRatioEl = document.getElementById("growth-io-ratio");
const exportNeuromlBtn = document.getElementById("export-neuroml");
const exportPynnBtn = document.getElementById("export-pynn");
const exportNirBtn = document.getElementById("export-nir");
const exportOnnxBtn = document.getElementById("export-onnx");
const exportTfliteBtn = document.getElementById("export-tflite");
const exportBiox6Btn = document.getElementById("export-biox6");
const previewBiox6Btn = document.getElementById("preview-biox6");
const ioInputSource = document.getElementById("io-input-source");
const ioInputUrl = document.getElementById("io-input-url");
const ioAerBase = document.getElementById("io-aer-base");
const ioSourceToggle = document.getElementById("io-source-toggle");
const ioSourceStatus = document.getElementById("io-source-status");
const ioPeripheralIndicator = document.getElementById("io-peripheral-indicator");
const ioVideoControls = document.getElementById("io-video-controls");
const ioVideoFile = document.getElementById("io-video-file");
const ioVideoFilePick = document.getElementById("io-video-file-pick");
const ioCameraDevice = document.getElementById("io-camera-device");
const ioCameraToggle = document.getElementById("io-camera-toggle");
const ioVideoPopout = document.getElementById("io-video-popout");
const ioVideoAudioControls = document.getElementById("io-video-audio-controls");
const ioVideoAudio = document.getElementById("io-video-audio");
const ioAudioDevice = document.getElementById("io-audio-device");
const ioDeviceRefresh = document.getElementById("io-device-refresh");
const ioVideoAudioStatus = document.getElementById("io-video-audio-status");
const ioVideoPreviewRow = document.getElementById("io-video-preview-row");
const ioVideoPreview = document.getElementById("io-video-preview");
const authOverlay = document.getElementById("auth-overlay");
const authMessage = document.getElementById("auth-message");
const authDivider = document.getElementById("auth-divider");
const sharedLoginBtn = document.getElementById("shared-login");
const loginForm = document.getElementById("login-form");
const loginUsername = document.getElementById("login-username");
const loginPassword = document.getElementById("login-password");
const loginError = document.getElementById("login-error");
const signupBtn = document.getElementById("signup-btn");
const oidcLogin = document.getElementById("oidc-login");
const userStatus = document.getElementById("user-status");
const logoutBtn = document.getElementById("logout-btn");
const webglSimulatorLink = document.getElementById("webgl-simulator-link");
const tokenBalanceEl = document.getElementById("token-balance");
const tokenBurnRateEl = document.getElementById("token-burn-rate");
const tokenFleetBurnRateEl = document.getElementById("token-fleet-burn-rate");
const tokenRateModelEl = document.getElementById("token-rate-model");
const tokenStatusNoteEl = document.getElementById("token-status-note");
const tokenRefreshBtn = document.getElementById("token-refresh");
const tokenVaultLink = document.getElementById("token-vault-link");
const tokenBuyLink = document.getElementById("token-buy-link");
const tokenBillingLink = document.getElementById("token-billing-link");
const tokenAdminLink = document.getElementById("token-admin-link");
const eqPanel = document.getElementById("eq-panel");
const eqEmpty = document.getElementById("eq-empty");
const scopeCanvas = document.getElementById("scope-canvas");
const scopeCtx = scopeCanvas ? scopeCanvas.getContext("2d") : null;
const neuromodCanvas = document.getElementById("neuromod-canvas");
const neuromodCtx = neuromodCanvas ? neuromodCanvas.getContext("2d") : null;
const neuromodChipEl = document.getElementById("neuromod-chip");
// Global neuromodulator samples from activity polls (newest last, bounded).
const neuromodHistory = [];
const NEUROMOD_HISTORY_MAX = 600;
const NEUROMOD_SERIES = [
  { key: "dopamine", label: "DA", color: "#f2c14e", scale: "level" },
  { key: "serotonin", label: "5-HT", color: "#b48ead", scale: "level" },
  { key: "noradrenaline", label: "NA", color: "#e06c5a", scale: "level" },
  { key: "acetylcholine", label: "ACh", color: "#5fb3b3", scale: "level" },
  { key: "stimuli", label: "stimuli", color: "#9ccc65", scale: "unit", dash: [4, 3] },
  { key: "synapse_energy", label: "syn energy", color: "#d0d0d0", scale: "norm", dash: [2, 2] }
];
const scopeProbesEl = document.getElementById("scope-probes");
const probeCountEl = document.getElementById("probe-count");
const rasterCanvas = document.getElementById("raster-canvas");
const rasterCtx = rasterCanvas ? rasterCanvas.getContext("2d") : null;
const rasterFramesEl = document.getElementById("raster-frames");
const inputRasterCanvas = document.getElementById("input-raster-canvas");
const inputRasterCtx = inputRasterCanvas ? inputRasterCanvas.getContext("2d") : null;
const inputRasterFramesEl = document.getElementById("input-raster-frames");
const surfaceTabs = document.querySelectorAll("[data-surface-tab]");
const dashboardSurface = document.getElementById("dashboard-surface");
const fpvSurface = document.getElementById("fpv-surface");
const fpvCanvas = document.getElementById("fpv-map");
const fpvCtx = fpvCanvas ? fpvCanvas.getContext("2d") : null;
const fpvSourceStatus = document.getElementById("fpv-source-status");
const fpvMapEmpty = document.getElementById("fpv-map-empty");
const fpvJobsEl = document.getElementById("fpv-jobs");
const fpvJobFeedback = document.getElementById("fpv-job-feedback");
const fpvSubmitBtn = document.getElementById("fpv-submit");
const fpvResolution = document.getElementById("fpv-resolution");
const fpvDetail = document.getElementById("fpv-detail");
const fpvDuration = document.getElementById("fpv-duration");
const fpvFrameRate = document.getElementById("fpv-frame-rate");
const fpvFocusActive = document.getElementById("fpv-focus-active");
const fpvZoom = document.getElementById("fpv-zoom");
const fpvZoomValue = document.getElementById("fpv-zoom-value");
const fpvStageInput = document.getElementById("fpv-stage");
const fpvStageLabel = document.getElementById("fpv-stage-label");
const fpvStageAutoInput = document.getElementById("fpv-stage-auto");
const fpvWaypointSelect = document.getElementById("fpv-selected-waypoint");
const placementSurface = document.getElementById("placement-surface");
const placementCanvas = document.getElementById("placement-canvas");
const placementCtx = placementCanvas ? placementCanvas.getContext("2d") : null;
const placementSummaryEl = document.getElementById("placement-summary");
const placementEmptyEl = document.getElementById("placement-empty");
const placementTableEl = document.getElementById("placement-table");
const placementDetailEl = document.getElementById("placement-detail");
const placementResetViewBtn = document.getElementById("placement-reset-view");
const probeSourceInput = document.getElementById("probe-source");
const probeLayerInput = document.getElementById("probe-layer");
const probeIndexInput = document.getElementById("probe-index");
const addProbeBtn = document.getElementById("add-probe");
const clearProbesBtn = document.getElementById("clear-probes");
const probeHint = document.getElementById("probe-hint");
const saveConfigBtn = document.getElementById("save-config");
const loadConfigBtn = document.getElementById("load-config");
const saveNetworkBtn = document.getElementById("save-network");
const loadNetworkBtn = document.getElementById("load-network");
const saveProbesBtn = document.getElementById("save-probes");
const loadProbesBtn = document.getElementById("load-probes");
const toolStatusEl = document.getElementById("tool-status");
const graphContextMenu = document.getElementById("graph-context-menu");
const graphContextTitle = document.getElementById("graph-context-title");
const graphContextDetails = document.getElementById("graph-context-details");
const graphAddProbeBtn = document.getElementById("graph-add-probe");
const POLL_MS = 2000;
const ACTIVITY_POLL_MS = 120;
const SNAPSHOT_POLL_TICK_MS = 500;
const SNAPSHOT_POLL_PLAYING_MS = 5000;
const SNAPSHOT_POLL_IDLE_MS = 20000;
const EQ_BANDS = 12;
const PROBE_HISTORY = 220;
// Keep the browser raster window aligned with the native Rust UI's
// `raster_cols` buffer. The displayed spike total is the sum over this window,
// so different lengths make two views of the same stream look inconsistent.
const RASTER_HISTORY = 240;
const MAX_RASTER_OUTPUTS = 4096;
const MAX_INPUT_RASTER_ROWS = 512;
const PROBE_HOLD_SAMPLES = 3;
const PROBE_RELEASE_STEP = 0.25;
const PROBE_COLORS = ["#71e0b1", "#ffd37a", "#7db8ff", "#ff9b7a", "#d4a8ff", "#9ce67a", "#ffcf99", "#8dd8ff"];
let bootstrapRuntimeDefaultUser = "";
let bootstrapDefaultNetwork = "";
let bootstrapDefaultNode = "";
const state = {
  targets: loadTargets(),
  cards: new Map(),
  active: loadActive(),
  activeNetwork: loadActiveNetwork(),
  activeNodeId: loadActiveNode(),
  networksByTarget: new Map(),
  statusByTarget: new Map(),
  graph: null,
  snapshot: null,
  activity: null,
  lastNetworkId: "",
  playingOverride: new Map(),
  view: {
    zoom: 1,
    offsetX: 0,
    offsetY: 0,
    rotation: 0
  },
  render: loadRenderSettings(),
  visualization: {
    latencySamples: [],
    latencyMs: 16,
    lastStageChangeAt: performance.now(),
    lastMeasuredAt: 0
  },
  lastModel: "",
  lastLearning: "",
  regionLabelStates: new Map(),
  io: loadIoSettings(),
  authMode: "none",
  allowSignup: false,
  centralAuth: false,
  user: null,
  identity: null,
  userConfigEnabled: false,
  commerce: {
    sharedLoginUrl: "",
    tokenVaultUrl: "",
    buyTokensUrl: "",
    billingDashboardUrl: "",
    billingAdminUrl: ""
  },
  token: {
    configured: false,
    balance: null,
    updatedAt: null,
    neuronDailyRate: 1,
    tokenVaultUrl: "",
    buyTokensUrl: "",
    billingDashboardUrl: "",
    billingAdminUrl: "",
    error: "",
    loading: false
  },
  runtime: {
    workspaces: [],
    activeWorkspace: loadActiveWorkspace(),
    userId: loadRuntimeUser(),
    defaultUser: "",
    autoscaler: null,
    details: new Map()
  },
  lastSnapshotPollAt: 0,
  snapshotFailures: 0,
  snapshotMeta: {
    sourceKey: "",
    savedAtMs: 0,
    projectionKey: ""
  },
  instrumentation: loadInstrumentationState(),
  placement: {
    visible: false,
    model: null,
    camera: { zoom: 1, offsetX: 0, offsetY: 0, rotation: 0 },
    selectedShardIds: new Set(),
    selectedLayers: new Set(),
    detailShardId: null,
    hitTargets: [],
    drag: null
  },
  fpv: {
    visible: false,
    scene: null,
    activeNodeIds: [],
    waypoints: [],
    waypointStages: [],
    selectedWaypointIndex: -1,
    jobs: [],
    sourceKey: "",
    loadingProjection: false,
    reloadProjectionAfterLoad: false,
    loadingJobs: false
  }
};
const routeParams = new URLSearchParams(window.location.search || "");
const routeNetworkOverride = (routeParams.get("network_id") || "").trim();
const routeNodeOverride = (routeParams.get("node_id") || "").trim();
if (routeNetworkOverride) state.activeNetwork = routeNetworkOverride;
if (routeNodeOverride) state.activeNodeId = routeNodeOverride;

function simulatorHref(networkId = state.activeNetwork, nodeId = state.activeNodeId) {
  const params = new URLSearchParams();
  if (networkId) params.set("network_id", networkId);
  if (nodeId) params.set("node_id", nodeId);
  const query = params.toString();
  return query ? `/sim/webgl?${query}` : "/sim/webgl";
}

function syncSimulatorLink() {
  if (webglSimulatorLink) webglSimulatorLink.href = simulatorHref();
}
const serviceAccessApi = window.NMServiceAccess || {
  getServiceAccessMap: () => ({}),
  getServiceAccess: (_sessionData, serviceKey) => ({
    service_key: String(serviceKey || "").trim().toLowerCase(),
    access_level: "none",
    public_access_level: "none",
    visible_access_level: "none",
    visible: false,
    can_request: false,
    can_observe: false,
    can_use: false,
    can_control: false
  }),
  getVisibleServices: () => []
};
let snapshotFetchInFlight = false;
let snapshotFetchQueued = false;
let snapshotBudgetRefreshTimer = 0;
let ioSourceRunner = null;
let ioPeripheralSessionId = null;
let ioPeripheralSessionOpening = false;
let runtimeStatusRequestSeq = 0;
let runtimeStatusFetchInFlight = false;
let runtimeStatusFetchQueued = false;
let activityRequestSeq = 0;
let activityFetchInFlight = false;
let activityFetchQueued = false;
let configSaveTimer = null;
let suppressUserConfigSave = false;
function parseAuthGroups(value) {
  if (!Array.isArray(value)) return [];
  const seen = new Set();
  return value.map(item => String(item || "").trim().toLowerCase()).filter(item => {
    if (!item || seen.has(item)) return false;
    seen.add(item);
    return true;
  });
}
function authActiveTeamLabel(value) {
  if (!value || typeof value !== "object") return "";
  return String(value.team_name || value.name || value.team_id || value.id || "").trim();
}
function normalizeAuthIdentity(payload) {
  var _payload$team_count, _payload$pending_invi;
  if (!payload || payload.authenticated === false) return null;
  const username = String(payload.username || payload.user || "").trim();
  if (!username) return null;
  const role = String(payload.role || "user").trim().toLowerCase() || "user";
  const groups = parseAuthGroups(payload.groups);
  if (!groups.includes(role)) {
    groups.unshift(role);
  }
  const activeTeam = payload.active_team && typeof payload.active_team === "object" ? payload.active_team : null;
  const teamCount = Math.max(0, Number((_payload$team_count = payload.team_count) !== null && _payload$team_count !== void 0 ? _payload$team_count : activeTeam ? 1 : 0) || 0);
  const pendingInvitationCount = Math.max(0, Number((_payload$pending_invi = payload.pending_invitation_count) !== null && _payload$pending_invi !== void 0 ? _payload$pending_invi : 0) || 0);
  const serviceAccess = serviceAccessApi.getServiceAccessMap(payload || {});
  const visibleServices = Array.isArray(payload.visible_services) ? payload.visible_services.map(service => String(service || "").trim().toLowerCase()).filter(Boolean) : serviceAccessApi.getVisibleServices(payload || {});
  return {
    username,
    role,
    groups,
    email: payload.email ? String(payload.email).trim() : null,
    activeTeam,
    activeTeamLabel: authActiveTeamLabel(activeTeam),
    teamCount,
    pendingInvitationCount,
    isAdmin: Boolean(payload.is_admin || role === "admin" || groups.includes("admin")),
    serviceAccess,
    visibleServices,
    aarnnAccess: serviceAccessApi.getServiceAccess(payload || {}, "aarnn"),
    billingAccess: serviceAccessApi.getServiceAccess(payload || {}, "billing")
  };
}
function clearRestrictedRuntimeState() {
  state.runtime.workspaces = [];
  state.runtime.details.clear();
  state.runtime.autoscaler = null;
  state.runtime.activeWorkspace = "";
  saveActiveWorkspace();
  state.snapshot = null;
  state.activity = null;
  state.graph = null;
  state.snapshotMeta = {
    sourceKey: "",
    savedAtMs: 0,
    projectionKey: ""
  };
  state.lastSnapshotPollAt = 0;
}
function applyAuthIdentity(payload) {
  state.identity = normalizeAuthIdentity(payload);
  state.user = state.identity ? state.identity.username : null;
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) {
    clearRestrictedRuntimeState();
  }
}
function hasAarnnRequestAccess() {
  return state.authMode === "none" || Boolean(state.identity && state.identity.aarnnAccess && state.identity.aarnnAccess.can_request);
}
function hasAarnnObserveAccess() {
  return state.authMode === "none" || Boolean(state.identity && state.identity.aarnnAccess && state.identity.aarnnAccess.can_observe);
}
function hasAarnnUseAccess() {
  return state.authMode === "none" || Boolean(state.identity && state.identity.aarnnAccess && state.identity.aarnnAccess.can_use);
}
function hasAarnnControlAccess() {
  return state.authMode === "none" || Boolean(state.identity && state.identity.aarnnAccess && state.identity.aarnnAccess.can_control);
}
function hasBillingUseAccess() {
  return Boolean(state.identity && state.identity.billingAccess && state.identity.billingAccess.can_use);
}
function hasBillingControlAccess() {
  return Boolean(state.identity && state.identity.billingAccess && state.identity.billingAccess.can_control);
}
function workspaceActionAllowed(action) {
  if (state.authMode === "none") {
    return true;
  }
  return action === "stop" || action === "reset" || action === "new" ? hasAarnnControlAccess() : hasAarnnUseAccess();
}
function userStatusLabel(identity) {
  if (!identity) return "Signed out";
  const parts = [`Signed in as ${identity.username}`];
  if (identity.groups.length) {
    parts.push(`groups: ${identity.groups.join(", ")}`);
  }
  if (identity.aarnnAccess && identity.aarnnAccess.visible) {
    parts.push(`AARNN access: ${identity.aarnnAccess.access_level}`);
  }
  if (identity.billingAccess && identity.billingAccess.visible) {
    parts.push(`billing: ${identity.billingAccess.access_level}`);
  }
  if (identity.activeTeamLabel) {
    parts.push(`team: ${identity.activeTeamLabel}`);
  }
  if (identity.teamCount > 1) {
    parts.push(`teams: ${identity.teamCount}`);
  }
  if (identity.pendingInvitationCount > 0) {
    parts.push(`invites: ${identity.pendingInvitationCount}`);
  }
  return parts.join(" | ");
}
function probeDefaultLabel(targetType, layer, index) {
  if (targetType === "hidden") {
    return `H${layer + 1}:${index} spike`;
  }
  if (targetType === "output") {
    return `O${index} spike`;
  }
  return `S${index} spike`;
}
function normalizeProbe(raw, fallbackId = 1) {
  const targetType = raw && typeof raw.targetType === "string" && ["sensory", "hidden", "output"].includes(raw.targetType) ? raw.targetType : "sensory";
  const layer = targetType === "hidden" ? Math.max(0, Math.trunc(Number((raw === null || raw === void 0 ? void 0 : raw.layer) || 0))) : 0;
  const index = Math.max(0, Math.trunc(Number((raw === null || raw === void 0 ? void 0 : raw.index) || 0)));
  const id = Math.max(1, Math.trunc(Number((raw === null || raw === void 0 ? void 0 : raw.id) || fallbackId)));
  return {
    id,
    targetType,
    layer,
    index,
    label: raw && typeof raw.label === "string" && raw.label.trim() ? raw.label.trim() : probeDefaultLabel(targetType, layer, index),
    color: raw && typeof raw.color === "string" && raw.color.trim() ? raw.color.trim() : PROBE_COLORS[(id - 1) % PROBE_COLORS.length],
    enabled: (raw === null || raw === void 0 ? void 0 : raw.enabled) !== false,
    samples: [],
    scopeLevel: 0,
    holdSamples: 0
  };
}
function serializeProbe(probe) {
  return {
    id: probe.id,
    targetType: probe.targetType,
    layer: probe.targetType === "hidden" ? probe.layer : 0,
    index: probe.index,
    label: probe.label,
    color: probe.color,
    enabled: probe.enabled !== false
  };
}
function serializeProbes() {
  var _state$instrumentatio;
  return (((_state$instrumentatio = state.instrumentation) === null || _state$instrumentatio === void 0 ? void 0 : _state$instrumentatio.probes) || []).map(serializeProbe);
}
function loadInstrumentationState() {
  let probes = [];
  try {
    const raw = localStorage.getItem("nm_instrumentation");
    if (raw) {
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed === null || parsed === void 0 ? void 0 : parsed.probes)) {
        probes = parsed.probes.map((probe, idx) => normalizeProbe(probe, idx + 1));
      }
    }
  } catch (_) {}
  const nextProbeId = probes.reduce((maxId, probe) => Math.max(maxId, probe.id), 0) + 1;
  return {
    probes,
    nextProbeId,
    eqBands: Array.from({
      length: EQ_BANDS
    }, () => 0),
    outputRaster: [],
    lastRasterStep: null,
    inputRaster: [],
    inputRasterNeuronCount: 0,
    lastInputRasterStep: null,
    screenNodes: [],
    contextTarget: null
  };
}
function saveInstrumentationState() {
  const payload = {
    probes: serializeProbes()
  };
  if (state.userConfigEnabled) {
    scheduleUserConfigSave();
    return;
  }
  localStorage.setItem("nm_instrumentation", JSON.stringify(payload));
}
function resetInstrumentationBuffers({
  keepProbes = true
} = {}) {
  state.instrumentation.eqBands = Array.from({
    length: EQ_BANDS
  }, () => 0);
  state.instrumentation.outputRaster = [];
  state.instrumentation.lastRasterStep = null;
  state.instrumentation.inputRaster = [];
  state.instrumentation.inputRasterNeuronCount = 0;
  state.instrumentation.lastInputRasterStep = null;
  state.instrumentation.screenNodes = [];
  state.instrumentation.contextTarget = null;
  if (keepProbes) {
    state.instrumentation.probes.forEach(probe => {
      probe.samples = [];
      probe.scopeLevel = 0;
      probe.holdSamples = 0;
    });
  } else {
    state.instrumentation.probes = [];
    state.instrumentation.nextProbeId = 1;
    saveInstrumentationState();
  }
}
function buildUserConfig() {
  const ioConfig = {
    sourceType: normalizeIoSourceType(state.io.sourceType),
    sourceUrl: typeof state.io.sourceUrl === "string" ? state.io.sourceUrl : "",
    aerBase: Number.isFinite(Number(state.io.aerBase)) ? Math.max(0, Math.trunc(Number(state.io.aerBase))) : 0,
    videoAudioEnabled: Boolean(state.io.videoAudioEnabled),
    cameraDeviceId: typeof state.io.cameraDeviceId === "string" ? state.io.cameraDeviceId : "",
    audioDeviceId: typeof state.io.audioDeviceId === "string" ? state.io.audioDeviceId : ""
  };
  return {
    targets: state.targets,
    active: state.active,
    activeNetwork: state.activeNetwork,
    activeNode: state.activeNodeId,
    activeWorkspace: state.runtime.activeWorkspace,
    render: state.render,
    io: ioConfig,
    instrumentation: {
      probes: serializeProbes()
    }
  };
}
function normalizeIoSourceType(value) {
  const source = String(value || "none");
  return ["none", "aer-http-stream", "video-file", "camera"].indexOf(source) >= 0 ? source : "none";
}
function scheduleUserConfigSave() {
  if (!state.userConfigEnabled || suppressUserConfigSave) return;
  if (configSaveTimer) clearTimeout(configSaveTimer);
  configSaveTimer = setTimeout(saveUserConfigNow, 300);
}
async function saveUserConfigNow() {
  if (!state.userConfigEnabled) return;
  try {
    await fetch("/api/user/config", {
      method: "POST",
      headers: {
        "Content-Type": "application/json"
      },
      body: JSON.stringify({
        config: buildUserConfig()
      })
    });
  } catch (e) {
    console.warn("Failed to save user config", e);
  }
}
function applyUserConfig(cfg) {
  if (!cfg || typeof cfg !== "object") return;
  suppressUserConfigSave = true;
  if (Array.isArray(cfg.targets)) state.targets = cfg.targets;
  if (typeof cfg.active === "string") state.active = cfg.active;
  if (typeof cfg.activeNetwork === "string") state.activeNetwork = cfg.activeNetwork;
  if (typeof cfg.activeNode === "string") state.activeNodeId = cfg.activeNode;
  if (typeof cfg.activeWorkspace === "string") state.runtime.activeWorkspace = cfg.activeWorkspace;
  if (cfg.render && typeof cfg.render === "object") {
    state.render = {
      ...loadRenderSettings(),
      ...cfg.render
    };
  }
  if (cfg.io && typeof cfg.io === "object") {
    state.io = {
      ...loadIoSettings(),
      ...cfg.io
    };
  }
  if (cfg.instrumentation && typeof cfg.instrumentation === "object") {
    const incoming = Array.isArray(cfg.instrumentation.probes) ? cfg.instrumentation.probes : [];
    state.instrumentation.probes = incoming.map((probe, idx) => normalizeProbe(probe, idx + 1));
    state.instrumentation.nextProbeId = state.instrumentation.probes.reduce((maxId, probe) => Math.max(maxId, probe.id), 0) + 1;
    resetInstrumentationBuffers();
  }
  if (routeNetworkOverride) state.activeNetwork = routeNetworkOverride;
  if (routeNodeOverride) state.activeNodeId = routeNodeOverride;
  syncSimulatorLink();
  renderInstrumentation();
  suppressUserConfigSave = false;
}
function loadTargets() {
  try {
    const raw = localStorage.getItem("nm_targets");
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (Array.isArray(parsed)) return parsed;
  } catch (_) {}
  return [];
}
function saveTargets() {
  if (state.userConfigEnabled) {
    scheduleUserConfigSave();
    return;
  }
  localStorage.setItem("nm_targets", JSON.stringify(state.targets));
}
function loadActive() {
  try {
    return localStorage.getItem("nm_active") || "";
  } catch (_) {
    return "";
  }
}
function saveActive() {
  if (state.userConfigEnabled) {
    scheduleUserConfigSave();
    return;
  }
  try {
    localStorage.setItem("nm_active", state.active);
  } catch (_) {}
}
function loadActiveNetwork() {
  try {
    return localStorage.getItem("nm_active_network") || "";
  } catch (_) {
    return "";
  }
}
function saveActiveNetwork() {
  if (state.userConfigEnabled) {
    scheduleUserConfigSave();
    return;
  }
  try {
    localStorage.setItem("nm_active_network", state.activeNetwork);
  } catch (_) {}
}
function loadActiveNode() {
  try {
    return localStorage.getItem("nm_active_node") || "";
  } catch (_) {
    return "";
  }
}
function loadActiveWorkspace() {
  try {
    return localStorage.getItem("nm_active_workspace") || "";
  } catch (_) {
    return "";
  }
}
function isGeneratedRuntimeUser(value) {
  return /^web-[a-z0-9]{8}$/i.test((value || "").trim());
}
function defaultRuntimeUser() {
  const configured = bootstrapRuntimeDefaultUser.trim();
  if (configured) {
    return configured;
  }
  return `web-${Math.random().toString(36).slice(2, 10)}`;
}
function loadRuntimeUser() {
  try {
    const existing = (localStorage.getItem("nm_runtime_user") || "").trim();
    if (existing) {
      return existing;
    }
    const generated = defaultRuntimeUser();
    localStorage.setItem("nm_runtime_user", generated);
    return generated;
  } catch (_) {
    return defaultRuntimeUser();
  }
}
function saveRuntimeUser() {
  try {
    localStorage.setItem("nm_runtime_user", (state.runtime.userId || "").trim());
  } catch (_) {}
}
function saveActiveWorkspace() {
  if (state.userConfigEnabled) {
    scheduleUserConfigSave();
    return;
  }
  try {
    localStorage.setItem("nm_active_workspace", state.runtime.activeWorkspace || "");
  } catch (_) {}
}
function authenticatedUsername() {
  if (typeof state.user === "string") {
    return state.user.trim();
  }
  return state.identity && typeof state.identity.username === "string" ? state.identity.username.trim() : "";
}
function workspaceOwnerId(workspace) {
  const explicit = typeof (workspace === null || workspace === void 0 ? void 0 : workspace.owner_id) === "string" ? workspace.owner_id.trim() : "";
  if (explicit) {
    return explicit;
  }
  const authenticatedUser = authenticatedUsername();
  if (authenticatedUser) {
    return authenticatedUser;
  }
  return (state.runtime.userId || "").trim() || "anonymous";
}
function workspaceSelectionKey(workspaceId, ownerId) {
  const id = typeof workspaceId === "string" ? workspaceId.trim() : "";
  if (!id) return "";
  const owner = typeof ownerId === "string" ? ownerId.trim() : "";
  return owner ? `${owner}::${id}` : id;
}
function workspaceSelectionKeyFor(workspace) {
  if (!workspace || typeof workspace !== "object") return "";
  return workspaceSelectionKey(workspace.workspace_id, workspaceOwnerId(workspace));
}
function parseWorkspaceSelectionKey(value) {
  const raw = typeof value === "string" ? value.trim() : "";
  if (!raw) {
    return {
      ownerId: "",
      workspaceId: ""
    };
  }
  const separatorIdx = raw.indexOf("::");
  if (separatorIdx < 0) {
    return {
      ownerId: "",
      workspaceId: raw
    };
  }
  return {
    ownerId: raw.slice(0, separatorIdx),
    workspaceId: raw.slice(separatorIdx + 2)
  };
}
function findWorkspaceBySelectionKey(selectionKey = state.runtime.activeWorkspace) {
  const raw = typeof selectionKey === "string" ? selectionKey.trim() : "";
  if (!raw) return null;
  const direct = state.runtime.workspaces.find(workspace => workspaceSelectionKeyFor(workspace) === raw);
  if (direct) {
    return direct;
  }
  const parsed = parseWorkspaceSelectionKey(raw);
  const workspaceId = parsed.workspaceId || raw;
  const matches = state.runtime.workspaces.filter(workspace => workspace.workspace_id === workspaceId);
  if (!matches.length) {
    return null;
  }
  if (parsed.ownerId) {
    const owned = matches.find(workspace => workspaceOwnerId(workspace) === parsed.ownerId);
    if (owned) {
      return owned;
    }
  }
  const currentOwner = authenticatedUsername() || (state.runtime.userId || "").trim();
  return matches.find(workspace => workspaceOwnerId(workspace) === currentOwner) || matches[0];
}
function workspaceBaseLabel(workspace) {
  if (!workspace) return "";
  const owner = workspaceOwnerId(workspace);
  const currentOwner = authenticatedUsername() || (state.runtime.userId || "").trim();
  const label = workspace.name || workspace.workspace_id;
  return owner && owner !== currentOwner ? `${label} [${owner}]` : label;
}
function workspaceStatusLabel(workspace) {
  if (!workspace) return "";
  return `${workspaceBaseLabel(workspace)}${workspace.running ? " (running)" : ""}`;
}
function buildWorkspaceApiUrl(workspace, suffix = "", params = {}) {
  const base = `/api/runtime/workspaces/${encodeURIComponent(workspace.workspace_id)}${suffix}`;
  const search = new URLSearchParams();
  const owner = workspaceOwnerId(workspace);
  if (owner) {
    search.set("owner", owner);
  }
  Object.entries(params || {}).forEach(([key, value]) => {
    if (value === null || typeof value === "undefined" || value === "") {
      return;
    }
    search.set(key, String(value));
  });
  const query = search.toString();
  return query ? `${base}?${query}` : base;
}
function normalizeExternalLink(value) {
  return typeof value === "string" ? value.trim() : "";
}
function currentAppPath() {
  return `${window.location.pathname || "/"}${window.location.search || ""}${window.location.hash || ""}` || "/";
}
function buildSharedLoginUrl() {
  const base = normalizeExternalLink(state.commerce.sharedLoginUrl);
  if (!base) {
    return "";
  }
  try {
    const url = new URL(base, window.location.origin);
    url.searchParams.set("launch", "aarnn");
    url.searchParams.set("next", currentAppPath());
    return url.toString();
  } catch (_) {
    const joiner = base.includes("?") ? "&" : "?";
    return `${base}${joiner}launch=aarnn&next=${encodeURIComponent(currentAppPath())}`;
  }
}
function formatTokenAmount(value, suffix = " tok") {
  const numeric = Number(value);
  if (!Number.isFinite(numeric)) {
    return "-";
  }
  return `${new Intl.NumberFormat("en-GB", {
    maximumFractionDigits: 0
  }).format(Math.max(0, Math.round(numeric)))}${suffix}`;
}
function formatTokenBurn(value) {
  return formatTokenAmount(value, " tok/day");
}
function formatTokenTimestamp(value) {
  if (!value) {
    return "";
  }
  const parsed = new Date(value);
  if (Number.isNaN(parsed.getTime())) {
    return "";
  }
  return new Intl.DateTimeFormat("en-GB", {
    year: "numeric",
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit"
  }).format(parsed);
}
function setLinkVisibility(node, url) {
  if (!node) return;
  const target = normalizeExternalLink(url);
  node.style.display = target ? "inline-flex" : "none";
  if (target) {
    node.href = target;
  } else {
    node.removeAttribute("href");
  }
}
function resetTokenState() {
  state.token.configured = false;
  state.token.balance = null;
  state.token.updatedAt = null;
  state.token.tokenVaultUrl = state.commerce.tokenVaultUrl;
  state.token.buyTokensUrl = state.commerce.buyTokensUrl;
  state.token.billingDashboardUrl = state.commerce.billingDashboardUrl;
  state.token.billingAdminUrl = state.commerce.billingAdminUrl;
  state.token.error = "";
  state.token.loading = false;
}
function applyBootstrapConfig(cfg = {}) {
  const defaultUser = cfg && typeof cfg.default_runtime_user === "string" ? cfg.default_runtime_user.trim() : "";
  bootstrapDefaultNetwork = cfg && typeof cfg.default_network === "string" ? cfg.default_network.trim() : "";
  bootstrapDefaultNode = cfg && typeof cfg.default_node === "string" ? cfg.default_node.trim() : "";
  if (!routeNetworkOverride && !state.activeNetwork && bootstrapDefaultNetwork) {
    state.activeNetwork = bootstrapDefaultNetwork;
  }
  if (!routeNodeOverride && !state.activeNodeId && bootstrapDefaultNode) {
    state.activeNodeId = bootstrapDefaultNode;
  }
  syncSimulatorLink();
  bootstrapRuntimeDefaultUser = defaultUser;
  state.runtime.defaultUser = defaultUser;
  state.commerce.sharedLoginUrl = normalizeExternalLink(cfg === null || cfg === void 0 ? void 0 : cfg.shared_login_url);
  state.commerce.tokenVaultUrl = normalizeExternalLink(cfg === null || cfg === void 0 ? void 0 : cfg.token_vault_url);
  state.commerce.buyTokensUrl = normalizeExternalLink(cfg === null || cfg === void 0 ? void 0 : cfg.buy_tokens_url);
  state.commerce.billingDashboardUrl = normalizeExternalLink(cfg === null || cfg === void 0 ? void 0 : cfg.billing_dashboard_url);
  state.commerce.billingAdminUrl = normalizeExternalLink(cfg === null || cfg === void 0 ? void 0 : cfg.billing_admin_url);
  const configuredRate = Number(cfg === null || cfg === void 0 ? void 0 : cfg.neuron_daily_rate);
  if (Number.isFinite(configuredRate) && configuredRate >= 0) {
    state.token.neuronDailyRate = configuredRate;
  }
  if (!state.token.tokenVaultUrl) {
    resetTokenState();
  } else {
    state.token.tokenVaultUrl = state.commerce.tokenVaultUrl;
    state.token.buyTokensUrl = state.commerce.buyTokensUrl;
    state.token.billingDashboardUrl = state.commerce.billingDashboardUrl;
    state.token.billingAdminUrl = state.commerce.billingAdminUrl;
  }
  if (state.authMode === "none" && defaultUser) {
    const current = (state.runtime.userId || "").trim();
    if (!current || isGeneratedRuntimeUser(current)) {
      state.runtime.userId = defaultUser;
      saveRuntimeUser();
    }
  }
}
async function loadBootstrapConfig() {
  try {
    const res = await fetch("/api/config");
    if (!res.ok) return null;
    const cfg = await res.json();
    applyBootstrapConfig(cfg);
    return cfg;
  } catch (_) {
    return null;
  }
}
function runtimeUserLabel() {
  if (state.authMode === "none") {
    return (state.runtime.userId || "").trim() || "anonymous";
  }
  const workspace = getActiveWorkspaceMeta();
  if (workspace) {
    return workspaceOwnerId(workspace);
  }
  return authenticatedUsername() || "authenticated";
}
function clusterModeAllowed() {
  // An authenticated principal with AARNN observation access may inspect the
  // configured shared System Neural Network. Workspace mode remains the
  // fallback for principals that only have tenant-runtime access.
  return state.authMode === "none" || hasAarnnObserveAccess();
}
function generatedManagementClient() {
  if (typeof window.AARNNGeneratedManagementClient !== "function") {
    return null;
  }
  if (!window.__aarnnGeneratedManagementClient) {
    window.__aarnnGeneratedManagementClient = new window.AARNNGeneratedManagementClient();
  }
  return window.__aarnnGeneratedManagementClient;
}
function runtimeFetch(path, options = {}) {
  const headers = new Headers(options.headers || {});
  if (state.authMode === "none") {
    const runtimeUser = (state.runtime.userId || "").trim();
    if (runtimeUser) {
      headers.set("x-nm-runtime-user", runtimeUser);
    }
  }
  const request = {
    ...options,
    headers
  };
  const client = generatedManagementClient();
  if (client) {
    return client.request(path, request);
  }
  return fetch(path, request);
}
let workspaceDisplayProjectionRequestTail = Promise.resolve();
const workspaceDisplayProjectionRetryDelaysMs = [500, 1000, 2000, 4000, 5000, 5000, 5000, 5000];
function fetchWorkspaceDisplayProjection(path, options = {}) {
  const request = workspaceDisplayProjectionRequestTail.catch(() => null).then(async () => {
    for (let attempt = 0; ; attempt += 1) {
      const response = await runtimeFetch(path);
      if (response.status !== 503) return response;
      const payload = await response.clone().json().catch(() => ({}));
      if (payload.retryable !== true || attempt >= workspaceDisplayProjectionRetryDelaysMs.length) return response;
      const baseDelayMs = workspaceDisplayProjectionRetryDelaysMs[attempt];
      const jitterMs = Math.floor(Math.random() * Math.min(1000, Math.max(100, baseDelayMs / 4)));
      const delayMs = baseDelayMs + jitterMs;
      if (typeof options.onBusyRetry === "function") {
        options.onBusyRetry({ attempt: attempt + 1, maxRetries: workspaceDisplayProjectionRetryDelaysMs.length, delayMs });
      }
      await new Promise(resolve => setTimeout(resolve, delayMs));
    }
  });
  workspaceDisplayProjectionRequestTail = request.then(() => null, () => null);
  return request;
}
function managementRequestId(prefix) {
  if (window.crypto && typeof window.crypto.randomUUID === "function") {
    return `${prefix}-${window.crypto.randomUUID()}`;
  }
  return `${prefix}-${Date.now()}-${Math.floor(Math.random() * 1000000)}`;
}
function waitForManagementOperation() {
  return new Promise(resolve => setTimeout(resolve, 100));
}
async function submitManagedWorkspaceOperation(workspace, action) {
  const management = generatedManagementClient();
  if (!management || !workspace) return false;
  const brainId = workspace.network_id || workspace.workspace_id || "";
  const principalId = authenticatedUsername() || runtimeUserLabel();
  if (!brainId || !principalId) return false;
  const statusResponse = await management.status(brainId);
  if (!statusResponse.ok) return false;
  const status = await statusResponse.json();
  const context = {
    request_id: managementRequestId("browser-request"),
    idempotency_key: managementRequestId("browser-operation"),
    expected_resource_version: Number(status.resource_version || 0),
    observed_leader_term: Number(status.leader_term || 0)
  };
  const acceptedResponse = await management.submitOperation(principalId, brainId, action, context);
  if (!acceptedResponse.ok) return false;
  const accepted = await acceptedResponse.json();
  const operationId = Number(accepted.operation_id || 0);
  if (!operationId) return false;
  for (let attempt = 0; attempt < 120; attempt += 1) {
    const response = await management.operation(operationId, brainId, Number(accepted.leader_term || status.leader_term || 0));
    if (!response.ok) return false;
    const operation = await response.json();
    if (operation.state === "succeeded") return true;
    if (operation.state === "failed" || operation.state === "cancelled") return false;
    await waitForManagementOperation();
  }
  return false;
}
function saveActiveNode() {
  if (state.userConfigEnabled) {
    scheduleUserConfigSave();
    return;
  }
  try {
    localStorage.setItem("nm_active_node", state.activeNodeId);
  } catch (_) {}
}
function loadRenderSettings() {
  try {
    const raw = localStorage.getItem("nm_render");
    if (!raw) throw new Error("missing");
    const parsed = JSON.parse(raw);
    const savedStage = parsed.visualizationStage === undefined
      ? (parsed.layout === "conventional" ? 1 : 4)
      : Math.max(1, Math.min(9, Math.trunc(Number(parsed.visualizationStage) || 5)));
    return {
      fullTopology: Boolean(parsed.fullTopology),
      edgeLimit: Number(parsed.edgeLimit || 6000),
      weightThreshold: Number(parsed.weightThreshold || 0.0),
      layout: savedStage <= 3 ? "conventional" : "aarnn",
      showRegionLabels: parsed.showRegionLabels !== undefined ? Boolean(parsed.showRegionLabels) : true,
      visualizationStage: savedStage,
      visualizationAuto: parsed.visualizationAuto !== false
    };
  } catch (_) {
    return {
      fullTopology: false,
      edgeLimit: 6000,
      weightThreshold: 0.0,
      layout: "aarnn",
      showRegionLabels: true,
      visualizationStage: 5,
      visualizationAuto: true
    };
  }
}
function loadIoSettings() {
  try {
    const raw = localStorage.getItem("nm_io");
    if (!raw) throw new Error("missing");
    const parsed = JSON.parse(raw);
    return {
      sourceType: normalizeIoSourceType(parsed.sourceType),
      sourceUrl: typeof parsed.sourceUrl === "string" ? parsed.sourceUrl : "",
      aerBase: Number.isFinite(Number(parsed.aerBase)) ? Math.max(0, Number(parsed.aerBase)) : 0,
      videoAudioEnabled: Boolean(parsed.videoAudioEnabled),
      videoHasAudio: false,
      cameraDeviceId: typeof parsed.cameraDeviceId === "string" ? parsed.cameraDeviceId : "",
      audioDeviceId: typeof parsed.audioDeviceId === "string" ? parsed.audioDeviceId : "",
      streaming: false,
      status: "Disconnected",
      statusClass: "io-status-idle",
      connectedAt: 0,
      defaultAddr: "",
      defaultNetworkId: "",
      videoStream: null,
      videoObjectUrl: "",
      videoPopup: null,
      videoName: "",
      cameraDevices: [],
      audioDevices: []
    };
  } catch (_) {
    return {
      sourceType: "none",
      sourceUrl: "",
      aerBase: 0,
      videoAudioEnabled: false,
      videoHasAudio: false,
      cameraDeviceId: "",
      audioDeviceId: "",
      streaming: false,
      status: "Disconnected",
      statusClass: "io-status-idle",
      connectedAt: 0,
      defaultAddr: "",
      defaultNetworkId: "",
      videoStream: null,
      videoObjectUrl: "",
      videoPopup: null,
      videoName: "",
      cameraDevices: [],
      audioDevices: []
    };
  }
}
function saveIoSettings() {
  const payload = {
    sourceType: normalizeIoSourceType(state.io.sourceType),
    sourceUrl: typeof state.io.sourceUrl === "string" ? state.io.sourceUrl.trim() : "",
    aerBase: Number.isFinite(Number(state.io.aerBase)) ? Math.max(0, Math.trunc(Number(state.io.aerBase))) : 0,
    videoAudioEnabled: Boolean(state.io.videoAudioEnabled),
    cameraDeviceId: typeof state.io.cameraDeviceId === "string" ? state.io.cameraDeviceId : "",
    audioDeviceId: typeof state.io.audioDeviceId === "string" ? state.io.audioDeviceId : ""
  };
  state.io.sourceType = payload.sourceType;
  state.io.sourceUrl = payload.sourceUrl;
  state.io.aerBase = payload.aerBase;
  if (state.userConfigEnabled) {
    scheduleUserConfigSave();
    return;
  }
  localStorage.setItem("nm_io", JSON.stringify(payload));
}
function updateMediaDeviceOptions() {
  if (ioCameraDevice) {
    const selected = state.io.cameraDeviceId || "";
    ioCameraDevice.innerHTML = `<option value="">System camera</option>`;
    const cameraLabels = new Map();
    state.io.cameraDevices.forEach((device, index) => {
      const baseLabel = device.label || `Camera ${index + 1}`;
      const occurrence = (cameraLabels.get(baseLabel) || 0) + 1;
      cameraLabels.set(baseLabel, occurrence);
      const label = occurrence > 1 ? `${baseLabel} (${occurrence})` : baseLabel;
      const option = document.createElement("option");
      option.value = device.deviceId;
      option.textContent = label;
      ioCameraDevice.appendChild(option);
    });
    ioCameraDevice.value = state.io.cameraDevices.some(device => device.deviceId === selected) ? selected : "";
  }
  if (ioAudioDevice) {
    const selected = state.io.audioDeviceId || "";
    ioAudioDevice.innerHTML = `<option value="">System microphone</option>`;
    const audioLabels = new Map();
    state.io.audioDevices.forEach((device, index) => {
      const baseLabel = device.label || `Microphone ${index + 1}`;
      const occurrence = (audioLabels.get(baseLabel) || 0) + 1;
      audioLabels.set(baseLabel, occurrence);
      const label = occurrence > 1 ? `${baseLabel} (${occurrence})` : baseLabel;
      const option = document.createElement("option");
      option.value = device.deviceId;
      option.textContent = label;
      ioAudioDevice.appendChild(option);
    });
    ioAudioDevice.value = state.io.audioDevices.some(device => device.deviceId === selected) ? selected : "";
  }
}
async function refreshMediaDevices() {
  if (!navigator.mediaDevices || !navigator.mediaDevices.enumerateDevices) {
    if (ioVideoAudioStatus) ioVideoAudioStatus.textContent = "Device enumeration is unavailable in this browser.";
    return;
  }
  try {
    const devices = await navigator.mediaDevices.enumerateDevices();
    state.io.cameraDevices = devices.filter(device => device.kind === "videoinput");
    state.io.audioDevices = devices.filter(device => device.kind === "audioinput");
    updateMediaDeviceOptions();
    if (ioVideoAudioStatus) {
      ioVideoAudioStatus.textContent = `${state.io.cameraDevices.length} camera(s), ${state.io.audioDevices.length} microphone(s) available.`;
    }
  } catch (error) {
    if (ioVideoAudioStatus) ioVideoAudioStatus.textContent = `Device enumeration failed: ${error.message || error}`;
  }
}
function saveRenderSettings() {
  if (state.userConfigEnabled) {
    scheduleUserConfigSave();
    return;
  }
  localStorage.setItem("nm_render", JSON.stringify(state.render));
}
async function initAuth() {
  await loadBootstrapConfig();
  try {
    const modeResp = await fetch("/api/auth/mode");
    if (modeResp.ok) {
      const data = await modeResp.json();
      state.authMode = data.mode || "none";
      state.allowSignup = Boolean(data.allow_signup);
      state.centralAuth = Boolean(data.central_auth);
    }
  } catch (_) {
    state.authMode = "none";
    state.centralAuth = false;
  }
  if (state.authMode === "none") {
    applyAuthIdentity(null);
    resetTokenState();
    setUserStatus(state.identity);
    syncTokenUi();
    hideAuthOverlay();
    return;
  }
  const meResp = await fetch("/api/me");
  if (meResp.ok) {
    const data = await meResp.json();
    applyAuthIdentity(data);
    state.userConfigEnabled = Boolean(state.user);
    setUserStatus(state.identity);
    await loadUserConfig();
    await loadRuntimeStatus();
    await loadTokenBalance();
    hideAuthOverlay();
  } else {
    applyAuthIdentity(null);
    state.userConfigEnabled = false;
    resetTokenState();
    syncTokenUi();
    showAuthOverlay();
  }
}
async function loadUserConfig() {
  try {
    const resp = await fetch("/api/user/config");
    if (!resp.ok) return;
    const data = await resp.json();
    applyUserConfig(data.config || {});
  } catch (e) {
    console.warn("Failed to load user config", e);
  }
}
function showAuthOverlay() {
  if (!authOverlay) return;
  authOverlay.classList.remove("hidden");
  if (loginError) loginError.textContent = "";
  const sharedLoginUrl = buildSharedLoginUrl();
  const sharedLoginAvailable = Boolean(sharedLoginUrl) && (state.authMode === "oidc" || state.centralAuth);
  if (authMessage) {
    authMessage.textContent = sharedLoginAvailable ? "Continue via NeuralMimicry Login to keep SSO aligned across products." : state.authMode === "oidc" ? "Continue with your SSO provider." : "Enter your credentials.";
  }
  if (sharedLoginBtn) {
    sharedLoginBtn.style.display = sharedLoginAvailable ? "inline-flex" : "none";
    if (sharedLoginAvailable) {
      sharedLoginBtn.href = sharedLoginUrl;
    } else {
      sharedLoginBtn.removeAttribute("href");
    }
  }
  if (loginForm) {
    loginForm.style.display = state.authMode === "local" ? "flex" : "none";
  }
  if (oidcLogin) {
    oidcLogin.style.display = state.authMode === "oidc" && !sharedLoginAvailable ? "inline-flex" : "none";
  }
  if (signupBtn) {
    signupBtn.style.display = state.allowSignup ? "inline-flex" : "none";
  }
  if (authDivider) {
    const showDivider = sharedLoginAvailable && state.authMode === "local";
    authDivider.style.display = showDivider ? "block" : "none";
    authDivider.textContent = "runtime fallback";
  }
}
function hideAuthOverlay() {
  if (!authOverlay) return;
  authOverlay.classList.add("hidden");
}
function setUserStatus(identity) {
  if (!userStatus) return;
  userStatus.textContent = userStatusLabel(identity);
  if (logoutBtn) {
    logoutBtn.style.display = identity ? "inline-flex" : "none";
  }
}
function submitAccessExchange(accessToken, nextPath) {
  const token = String(accessToken || "").trim();
  if (!token) {
    return false;
  }
  const form = document.createElement("form");
  form.method = "POST";
  form.action = "/auth/access/exchange";
  form.style.display = "none";
  const fields = {
    access_token: token,
    next: nextPath || "/"
  };
  Object.entries(fields).forEach(([name, value]) => {
    const input = document.createElement("input");
    input.type = "hidden";
    input.name = name;
    input.value = value;
    form.appendChild(input);
  });
  document.body.appendChild(form);
  form.submit();
  return true;
}
async function performLogin(username, password) {
  if (!username || !password) {
    showAuthError("Enter username and password.");
    return;
  }
  try {
    const resp = await fetch("/api/login", {
      method: "POST",
      headers: {
        "Content-Type": "application/json"
      },
      body: JSON.stringify({
        username,
        password
      })
    });
    if (!resp.ok) {
      const data = await resp.json().catch(() => ({}));
      showAuthError(data.error || "Login failed.");
      return;
    }
    const data = await resp.json();
    const nextPath = `${window.location.pathname || "/"}${window.location.search || ""}` || "/";
    if (submitAccessExchange(data === null || data === void 0 ? void 0 : data.access_token, nextPath)) {
      return;
    }
    applyAuthIdentity(data && typeof data === "object" ? data : {
      username
    });
    state.userConfigEnabled = Boolean(state.user);
    setUserStatus(state.identity);
    await loadUserConfig();
    await loadRuntimeStatus();
    await loadTokenBalance();
    resetTargetsUi();
    await initTargets();
    refreshNetworkSelect();
    if (isWorkspaceMode()) {
      await fetchSnapshotForActive();
      await pollActivity();
    }
    syncRenderControls();
    syncIoControls();
    renderInstrumentation();
    hideAuthOverlay();
  } catch (e) {
    showAuthError("Login failed.");
  }
}
async function performSignup(username, password) {
  if (!username || !password) {
    showAuthError("Enter username and password.");
    return;
  }
  try {
    const resp = await fetch("/api/signup", {
      method: "POST",
      headers: {
        "Content-Type": "application/json"
      },
      body: JSON.stringify({
        username,
        password
      })
    });
    if (!resp.ok) {
      const data = await resp.json().catch(() => ({}));
      showAuthError(data.error || "Sign-up failed.");
      return;
    }
    showAuthError("Sign-up successful. Please sign in.");
  } catch (e) {
    showAuthError("Sign-up failed.");
  }
}
async function performLogout() {
  if (state.io.streaming) {
    stopIoSourceStream();
  }
  try {
    await fetch("/api/logout", {
      method: "POST"
    });
  } catch (_) {}
  applyAuthIdentity(null);
  state.userConfigEnabled = false;
  state.targets = [];
  state.active = "";
  state.activeNetwork = "";
  state.activeNodeId = "";
  state.statusByTarget.clear();
  state.networksByTarget.clear();
  state.runtime.workspaces = [];
  state.runtime.details.clear();
  state.runtime.autoscaler = null;
  resetTokenState();
  state.snapshot = null;
  state.activity = null;
  state.graph = null;
  state.snapshotMeta = {
    sourceKey: "",
    savedAtMs: 0,
    projectionKey: ""
  };
  resetTargetsUi();
  refreshWorkspaceSelect();
  setPlaceholder();
  drawNetwork();
  setUserStatus(state.identity);
  syncTokenUi();
  if (state.authMode !== "none") {
    showAuthOverlay();
  }
}
function showAuthError(message) {
  if (!loginError) return;
  loginError.textContent = message;
}
function resetTargetsUi() {
  state.cards.forEach(card => card.node.remove());
  state.cards.clear();
  targetContainer.innerHTML = "";
}
function normalizeAddr(addr) {
  if (!addr) return "";
  if (!addr.startsWith("http://") && !addr.startsWith("https://")) {
    return `http://${addr}`;
  }
  return addr;
}
function statusHealthScore(status) {
  if (!status || typeof status !== "object") return 0;
  const nodes = Array.isArray(status.nodes) ? status.nodes.length : 0;
  const networks = Array.isArray(status.networks) ? status.networks.length : 0;
  return nodes * 100 + networks;
}
function nodeIdentity(node) {
  if (!node || typeof node !== "object") return "";
  if (node.node_id) return `id:${node.node_id}`;
  if (node.address) return `addr:${node.address}`;
  return "";
}
function mergeDistributions(base, incoming) {
  const merged = new Map();
  (Array.isArray(base) ? base : []).forEach(entry => {
    if (!entry || !entry.node_id) return;
    merged.set(entry.node_id, entry);
  });
  (Array.isArray(incoming) ? incoming : []).forEach(entry => {
    if (!entry || !entry.node_id) return;
    const current = merged.get(entry.node_id);
    if (!current) {
      merged.set(entry.node_id, entry);
      return;
    }
    const currentLayers = Array.isArray(current.layers) ? current.layers : [];
    const nextLayers = Array.isArray(entry.layers) ? entry.layers : [];
    const currentCounts = current.layer_neuron_counts && typeof current.layer_neuron_counts === "object" ? current.layer_neuron_counts : {};
    const nextCounts = entry.layer_neuron_counts && typeof entry.layer_neuron_counts === "object" ? entry.layer_neuron_counts : {};
    const currentCountTotal = currentLayers.reduce((sum, layer) => sum + Number(currentCounts[layer] || 0), 0);
    const nextCountTotal = nextLayers.reduce((sum, layer) => sum + Number(nextCounts[layer] || 0), 0);
    const sameLayers = currentLayers.length === nextLayers.length && currentLayers.every(layer => nextLayers.indexOf(layer) >= 0);

    // Heartbeat and orchestrator polls can arrive in either order.  Preserve a
    // known count when a rebuilding distribution briefly reports an empty map,
    // while allowing a real reassignment or growth observation to replace it.
    if (sameLayers) {
      const counts = { ...currentCounts };
      Object.keys(nextCounts).forEach(layer => {
        counts[layer] = Math.max(Number(counts[layer] || 0), Number(nextCounts[layer] || 0));
      });
      merged.set(entry.node_id, {
        ...current,
        ...entry,
        layers: nextLayers.length ? nextLayers : currentLayers,
        layer_neuron_counts: counts
      });
    } else if (nextLayers.length > 0 && (nextCountTotal > 0 || currentCountTotal === 0)) {
      merged.set(entry.node_id, entry);
    }
  });
  return Array.from(merged.values());
}
function mergeHierarchicalPlacements(base, incoming) {
  const merged = new Map();
  (Array.isArray(base) ? base : []).forEach(record => {
    if (!record || !record.shard_id) return;
    merged.set(`${record.shard_id}:${record.role || "active"}`, record);
  });
  (Array.isArray(incoming) ? incoming : []).forEach(record => {
    if (!record || !record.shard_id) return;
    // The latest status snapshot wins for a stable parent/role identity. The
    // child list is already the bounded placement projection for that parent.
    merged.set(`${record.shard_id}:${record.role || "active"}`, record);
  });
  return Array.from(merged.values());
}
function aggregateClusterStatus() {
  const nodesById = new Map();
  const networksById = new Map();
  state.statusByTarget.forEach(status => {
    const nodes = Array.isArray(status === null || status === void 0 ? void 0 : status.nodes) ? status.nodes : [];
    nodes.forEach(node => {
      const key = nodeIdentity(node);
      if (!key) return;
      const current = nodesById.get(key);
      if (!current) {
        nodesById.set(key, node);
        return;
      }
      const currentNetworks = Array.isArray(current.active_networks) ? current.active_networks.length : 0;
      const nextNetworks = Array.isArray(node.active_networks) ? node.active_networks.length : 0;
      if (nextNetworks > currentNetworks || Number(node.capacity_score || 0) > Number(current.capacity_score || 0)) {
        nodesById.set(key, node);
      }
    });
    const networks = Array.isArray(status === null || status === void 0 ? void 0 : status.networks) ? status.networks : [];
    networks.forEach(net => {
      if (!net || !net.network_id) return;
      const current = networksById.get(net.network_id);
      if (!current) {
        networksById.set(net.network_id, net);
        return;
      }
      const merged = {
        ...current,
        ...net
      };
      merged.playing = Boolean(current.playing) || Boolean(net.playing);
      merged.total_neurons = Math.max(Number(current.total_neurons || 0), Number(net.total_neurons || 0));
      merged.num_layers = Math.max(Number(current.num_layers || 0), Number(net.num_layers || 0));
      merged.desired_aarnn_depth = Math.max(Number(current.desired_aarnn_depth || 0), Number(net.desired_aarnn_depth || 0));
      merged.distribution = mergeDistributions(current.distribution, net.distribution);
      merged.hierarchical_shards = mergeHierarchicalPlacements(current.hierarchical_shards, net.hierarchical_shards);
      networksById.set(net.network_id, merged);
    });
  });
  const nodes = Array.from(nodesById.values()).sort((a, b) => (a.node_id || a.address || "").localeCompare(b.node_id || b.address || ""));
  const networks = Array.from(networksById.values()).sort((a, b) => (a.network_id || "").localeCompare(b.network_id || ""));
  return {
    nodes,
    networks
  };
}
function isWorkspaceMode() {
  return !clusterModeAllowed() || Boolean(state.runtime.activeWorkspace);
}
function getActiveWorkspaceMeta() {
  return findWorkspaceBySelectionKey(state.runtime.activeWorkspace);
}
function getActiveWorkspaceDetail() {
  const workspace = getActiveWorkspaceMeta();
  if (workspace) {
    return state.runtime.details.get(workspaceSelectionKeyFor(workspace)) || null;
  }
  return state.runtime.details.get(state.runtime.activeWorkspace) || null;
}
function cacheWorkspaceDetail(detail) {
  var _detail$summary;
  const summary = detail === null || detail === void 0 ? void 0 : detail.summary;
  const workspaceId = summary === null || summary === void 0 ? void 0 : summary.workspace_id;
  if (!workspaceId) return;
  const workspaceKey = workspaceSelectionKeyFor(summary);
  state.runtime.details.set(workspaceKey, detail);
  const idx = state.runtime.workspaces.findIndex(workspace => workspaceSelectionKeyFor(workspace) === workspaceKey);
  if (idx >= 0) {
    state.runtime.workspaces[idx] = {
      ...state.runtime.workspaces[idx],
      ...summary
    };
  } else {
    state.runtime.workspaces.push(summary);
  }
}
async function loadWorkspaceDetail(workspaceRef = state.runtime.activeWorkspace) {
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) return null;
  const workspace = typeof workspaceRef === "string" ? findWorkspaceBySelectionKey(workspaceRef) : workspaceRef;
  if (!workspace) return null;
  const workspaceKey = workspaceSelectionKeyFor(workspace);
  try {
    const resp = await runtimeFetch(buildWorkspaceApiUrl(workspace));
    if (!resp.ok) {
      if (resp.status === 404) {
        state.runtime.details.delete(workspaceKey);
      }
      return null;
    }
    const detail = await resp.json();
    cacheWorkspaceDetail(detail);
    return detail;
  } catch (_) {
    return null;
  }
}
function activeSource() {
  if (isWorkspaceMode()) {
    const workspace = getActiveWorkspaceMeta();
    if (workspace) {
      return {
        kind: "workspace",
        workspace,
        networkId: workspace.network_id || workspace.workspace_id
      };
    }
    if (!clusterModeAllowed()) {
      return null;
    }
  }
  if (state.active && state.activeNetwork) {
    return {
      kind: "cluster",
      addr: state.active,
      networkId: state.activeNetwork,
      nodeId: state.activeNodeId || ""
    };
  }
  return null;
}

function placementActivityForLayers(layers, activity, fallbackTotal) {
  const hidden = Array.isArray(activity && activity.hidden) ? activity.hidden : [];
  const output = activity && activity.output ? activity.output : { indices: [] };
  let active = 0;
  let observed = 0;
  for (const layer of layers) {
    const layerIndex = Number(layer);
    // Distributed placement layer numbers exclude the sensory input vector:
    // layer 0 is the first hidden/biological shard, and the output layer is
    // immediately after the last hidden activity envelope.  The activity
    // response keeps sensory separate, so using it for layer 0 makes every
    // original hidden neuron appear idle and shifts hidden activity onto the
    // output shard.
    const envelope = layerIndex >= 0 && layerIndex < hidden.length
      ? hidden[layerIndex]
      : layerIndex === hidden.length
        ? output
        : { indices: [] };
    const indices = Array.isArray(envelope && envelope.indices) ? envelope.indices : [];
    active += indices.length;
    observed += indices.length ? Math.max(indices.length, Number(fallbackTotal || 0)) : 0;
  }
  const total = Math.max(0, Number(fallbackTotal || observed || 0));
  return {
    active: Math.min(active, total || active),
    total,
    score: total > 0 ? Math.max(0, Math.min(1, active / total)) : 0
  };
}

function evenLayerShards(nodeIds, layerCount, totalNeurons) {
  const count = Math.max(1, nodeIds.length);
  const layers = Math.max(1, layerCount);
  return nodeIds.map((nodeId, index) => {
    // Use ceil boundaries so a layer is assigned to at most one node when
    // more nodes than layers are visible. Round cumulative boundaries rather
    // than each shard independently so estimated counts add to the configured
    // network total exactly.
    const start = Math.ceil(index * layers / count);
    const end = Math.ceil((index + 1) * layers / count);
    const ownedLayers = Array.from({ length: Math.max(0, end - start) }, (_, offset) => start + offset);
    const neuronCount = Math.round(Number(totalNeurons || 0) * end / layers)
      - Math.round(Number(totalNeurons || 0) * start / layers);
    return {
      id: `${nodeId}:virtual-${index}`,
      layers: ownedLayers,
      neuronCount,
      source: "workspace projection"
    };
  });
}

// Hierarchical telemetry is intentionally consumed as a read-only projection.
// A parent area shard may have sub-shards on several hosts, so the placement
// view groups each parent/role by its physical host while retaining the
// parent identity, area, layer list and child IDs on every visible card.
function buildHierarchicalPlacementModel(network, status, activity, movements, sourceNetworkId) {
  const records = Array.isArray(network && network.hierarchical_shards)
    ? network.hierarchical_shards.filter(record => record && Array.isArray(record.sub_shards) && record.sub_shards.length)
    : [];
  if (!records.length) return null;
  const nodeById = new Map((status && status.nodes || []).map(node => [node.node_id || node.address, node]));
  const fragments = new Map();
  records.forEach(record => {
    const subs = record.sub_shards || [];
    const hosts = Array.from(new Set(subs.map(sub => String(sub.active_node || "").trim()).filter(Boolean)));
    if (!hosts.length && record.active_node) hosts.push(String(record.active_node));
    hosts.forEach(nodeId => {
      const hostSubs = subs.filter(sub => String(sub.active_node || "") === nodeId);
      const layers = Array.from(new Set((hostSubs.length
        ? hostSubs.map(sub => Number(sub.layer))
        : (record.layers || []).map(layer => Number(layer)))
        .filter(Number.isFinite))).sort((a, b) => a - b);
      const key = `${record.shard_id}:${record.role || "active"}:${nodeId}`;
      const existing = fragments.get(key) || {
        id: key,
        parentShardId: String(record.shard_id || ""),
        groupId: String(record.group_id || sourceNetworkId || ""),
        areaId: Number(record.area_id || 0),
        areaLabel: String(record.area_label || `area-${Number(record.area_id || 0)}`),
        role: String(record.role || "active").toLowerCase() === "backup" ? "backup" : "active",
        nodeId,
        layers: [],
        subShardIds: [],
        neuronCount: 0,
        latencyUs: Number(record.latency_to_group_anchor_us || 0),
        source: String(record.source || "hierarchical planner")
      };
      existing.layers = Array.from(new Set(existing.layers.concat(layers))).sort((a, b) => a - b);
      existing.subShardIds.push(...hostSubs.map(sub => String(sub.sub_shard_id || "")).filter(Boolean));
      existing.neuronCount += hostSubs.length
        ? hostSubs.reduce((sum, sub) => sum + Number(sub.neuron_count || 0), 0)
        : (record.layers || []).reduce((sum, layer) => sum + Number(layer.neuron_count || 0), 0);
      existing.latencyUs = Math.max(existing.latencyUs, ...hostSubs.map(sub => Number(sub.latency_to_group_anchor_us || 0)));
      fragments.set(key, existing);
    });
  });
  const nodesById = new Map();
  let activeNeuronTotal = 0;
  let backupNeuronTotal = 0;
  Array.from(fragments.values()).sort((a, b) => a.nodeId.localeCompare(b.nodeId) || a.id.localeCompare(b.id)).forEach(fragment => {
    const node = nodeById.get(fragment.nodeId) || {};
    if (!nodesById.has(fragment.nodeId)) {
      nodesById.set(fragment.nodeId, {
        id: fragment.nodeId,
        host: node.address || fragment.nodeId,
        address: node.address || "unreported",
        cpu: Number.isFinite(Number(node.cpu_usage)) ? Number(node.cpu_usage) : null,
        shards: []
      });
    }
    const metric = placementActivityForLayers(fragment.layers, activity, fragment.neuronCount);
    const shard = {
      id: fragment.id,
      parentShardId: fragment.parentShardId,
      groupId: fragment.groupId,
      areaId: fragment.areaId,
      layers: fragment.layers,
      subShardIds: fragment.subShardIds,
      subShardCount: fragment.subShardIds.length,
      neuronCount: fragment.neuronCount,
      neuronCountKnown: true,
      role: fragment.role,
      latencyUs: fragment.latencyUs,
      hierarchical: true,
      source: fragment.source,
      ...metric,
      movements: movementsForPlacementShard(movements, fragment.nodeId, fragment.role, fragment.layers)
    };
    nodesById.get(fragment.nodeId).shards.push(shard);
    if (fragment.role === "backup") backupNeuronTotal += fragment.neuronCount;
    else activeNeuronTotal += fragment.neuronCount;
  });
  (status && status.nodes || []).filter(node => (node.active_networks || []).includes(sourceNetworkId)).forEach(node => {
    const nodeId = node.node_id || node.address;
    if (!nodesById.has(nodeId)) nodesById.set(nodeId, {
      id: nodeId,
      host: node.address || nodeId,
      address: node.address || "unreported",
      cpu: Number.isFinite(Number(node.cpu_usage)) ? Number(node.cpu_usage) : null,
      shards: []
    });
  });
  return {
    networkId: network.network_id,
    nodes: Array.from(nodesById.values()).sort((a, b) => a.id.localeCompare(b.id)),
    movements,
    activeNeuronTotal,
    backupNeuronTotal,
    activeNeuronTotalKnown: true,
    backupNeuronTotalKnown: true,
    configuredNeuronTotal: Number(network.total_neurons || 0),
    step: activity.sim_step,
    sourceLabel: "hierarchical placement telemetry",
    hierarchical: true,
    areaShardCount: records.length,
    layerCount: Array.from(new Set(records.flatMap(record => (record.layers || []).map(layer => Number(layer.layer))))).length,
    subShardCount: records.reduce((sum, record) => sum + (record.sub_shards || []).length, 0),
    reported: true
  };
}

function buildPlacementModel() {
  const source = activeSource();
  if (!source) return null;
  const activity = state.activity || {};
  if (source.kind === "workspace") {
    const workspace = source.workspace;
    const detail = getActiveWorkspaceDetail();
    const meta = workspaceNetworkMeta(workspace, detail) || {};
    const distribution = workspaceDistributedNodeMeta(workspace, detail);
    const reportedDistribution = detail && detail.summary && Array.isArray(detail.summary.distributed_distribution)
      ? detail.summary.distributed_distribution
      : [];
    const reportedNodeIds = reportedDistribution
      .map(entry => String(entry && entry.node_id || "").trim())
      .filter(Boolean);
    const nodeIds = distribution.nodeIds.length
      ? distribution.nodeIds
      : reportedNodeIds.length
        ? reportedNodeIds
        : ["local"];
    const autoscaler = state.runtime.autoscaler || {};
    const hosts = Array.isArray(autoscaler.active_remote_host_ids) ? autoscaler.active_remote_host_ids : [];
    const nodes = nodeIds.map((nodeId, index) => {
      const host = nodeId === "local" ? "local host" : hosts[index - 1] || nodeId;
      return {
        id: nodeId,
        host,
        address: "runtime-managed",
        cpu: null,
        shards: []
      };
    });
    if (reportedDistribution.length) {
      const nodesById = new Map(nodes.map(node => [node.id, node]));
      reportedDistribution.forEach(entry => {
        const nodeId = String(entry && entry.node_id || "").trim();
        if (!nodeId) return;
        const node = nodesById.get(nodeId);
        if (!node) return;
        const layerCounts = entry && entry.layer_neuron_counts && typeof entry.layer_neuron_counts === "object"
          ? entry.layer_neuron_counts
          : {};
        const layers = (Array.isArray(entry.layers) ? entry.layers : Object.keys(layerCounts))
          .map(Number).filter(Number.isFinite).sort((a, b) => a - b);
        if (layers.length) {
          const neuronCount = placementNeuronCount(layers, layerCounts, meta.total_neurons);
          node.shards.push({
            id: placementShardId(nodeId, "active", layers),
            layers,
            neuronCount,
            neuronCountKnown: placementNeuronCountKnown(layers, layerCounts),
            role: "active",
            ...placementActivityForLayers(layers, activity, neuronCount),
            movements: [],
            source: "workspace orchestrator report"
          });
        }
        const backupLayers = (Array.isArray(entry.backup_layers) ? entry.backup_layers : [])
          .map(Number).filter(Number.isFinite).sort((a, b) => a - b);
        if (backupLayers.length) {
          const neuronCount = placementNeuronCount(backupLayers, layerCounts, 0);
          node.shards.push({
            id: placementShardId(nodeId, "backup", backupLayers),
            layers: backupLayers,
            neuronCount,
            neuronCountKnown: placementNeuronCountKnown(backupLayers, layerCounts),
            role: "backup",
            ...placementActivityForLayers(backupLayers, activity, neuronCount),
            movements: [],
            source: "workspace orchestrator replica report"
          });
        }
      });
      return {
        networkId: meta.network_id || source.networkId,
        nodes,
        movements: [],
        step: activity.sim_step,
        sourceLabel: "workspace orchestrator report",
        reported: true
      };
    }
    evenLayerShards(nodeIds, meta.num_layers || 1, meta.total_neurons || 0).forEach((shard, index) => {
      const layers = shard.layers;
      const metric = placementActivityForLayers(layers, activity, shard.neuronCount);
      nodes[index].shards.push({
        ...shard,
        ...metric,
        neuronCountKnown: nodeIds.length === 1,
        neuronCountEstimated: nodeIds.length > 1,
        id: placementShardId(nodes[index].id, "active", layers),
        role: "active",
        movements: []
      });
    });
    return {
      networkId: meta.network_id || source.networkId,
      nodes,
      movements: [],
      step: activity.sim_step,
      sourceLabel: "workspace runtime projection",
      reported: false
    };
  }

  const status = state.statusByTarget.get(source.addr);
  const network = (status && Array.isArray(status.networks) ? status.networks : []).find(item => item.network_id === source.networkId);
  if (!network) return null;
  const movements = (network.shard_movements || []).map(normalizePlacementMovement).filter(Boolean);
  const hierarchicalModel = buildHierarchicalPlacementModel(network, status, activity, movements, source.networkId);
  if (hierarchicalModel) return hierarchicalModel;
  const totals = placementNeuronTotals(network.distribution);
  const nodeById = new Map((status.nodes || []).map(node => [node.node_id || node.address, node]));
  const nodesById = new Map();
  (network.distribution || []).forEach(distribution => {
    const nodeId = String(distribution.node_id || "unassigned");
    const node = nodeById.get(nodeId) || {};
    const layerCounts = distribution.layer_neuron_counts || {};
    const layers = (distribution.layers || Object.keys(layerCounts)).map(Number).filter(Number.isFinite).sort((a, b) => a - b);
    const neuronCount = placementNeuronCount(layers, layerCounts, network.total_neurons);
    const metric = placementActivityForLayers(layers, activity, neuronCount);
    if (!nodesById.has(nodeId)) {
      nodesById.set(nodeId, {
        id: nodeId,
        host: node.address || nodeId,
        address: node.address || "unreported",
        cpu: Number.isFinite(Number(node.cpu_usage)) ? Number(node.cpu_usage) : null,
        shards: []
      });
    }
    nodesById.get(nodeId).shards.push({
      id: placementShardId(nodeId, "active", layers),
      layers,
      neuronCount,
      neuronCountKnown: placementNeuronCountKnown(layers, layerCounts),
      role: "active",
      ...metric,
      movements: movementsForPlacementShard(movements, nodeId, "active", layers),
      source: "orchestrator report"
    });
    const backupLayers = (distribution.backup_layers || []).map(Number).filter(Number.isFinite).sort((a, b) => a - b);
    if (backupLayers.length) {
      const backupNeuronCount = placementNeuronCount(backupLayers, layerCounts, 0);
      const backupMetric = placementActivityForLayers(backupLayers, activity, backupNeuronCount);
      nodesById.get(nodeId).shards.push({
        id: placementShardId(nodeId, "backup", backupLayers),
        layers: backupLayers,
        neuronCount: backupNeuronCount,
        neuronCountKnown: placementNeuronCountKnown(backupLayers, layerCounts),
        role: "backup",
        ...backupMetric,
        movements: movementsForPlacementShard(movements, nodeId, "backup", backupLayers),
        source: "orchestrator replica report"
      });
    }
  });
  (status.nodes || []).filter(node => (node.active_networks || []).includes(source.networkId)).forEach(node => {
    const nodeId = node.node_id || node.address;
    if (!nodesById.has(nodeId)) nodesById.set(nodeId, {
      id: nodeId,
      host: node.address || nodeId,
      address: node.address || "unreported",
      cpu: Number.isFinite(Number(node.cpu_usage)) ? Number(node.cpu_usage) : null,
      shards: []
    });
  });
  return {
    networkId: network.network_id,
    nodes: Array.from(nodesById.values()).sort((a, b) => a.id.localeCompare(b.id)),
    movements,
    activeNeuronTotal: totals.active,
    backupNeuronTotal: totals.backup,
    activeNeuronTotalKnown: totals.activeKnown,
    backupNeuronTotalKnown: totals.backupKnown,
    configuredNeuronTotal: Number(network.total_neurons || 0),
    step: activity.sim_step,
    sourceLabel: "orchestrator report",
    reported: true
  };
}

function placementActivityColor(score) {
  const value = Math.max(0, Math.min(1, Number(score) || 0));
  if (value >= 0.6) return "#ff795e";
  if (value >= 0.15) return "#ffd37a";
  return "#66869b";
}

function normalizePlacementMovement(movement) {
  if (!movement || typeof movement !== "object") return null;
  const phase = String(movement.phase || "").toLowerCase();
  const role = String(movement.role || "active").toLowerCase() === "backup" ? "backup" : "active";
  if (phase !== "moving" && phase !== "considering") return null;
  return {
    shardId: String(movement.shard_id || ""),
    sourceNode: String(movement.source_node || ""),
    destinationNode: String(movement.destination_node || ""),
    role,
    phase,
    progress: Math.max(0, Math.min(1, Number(movement.progress_milli || 0) / 1000)),
    reason: String(movement.reason || ""),
    updatedAtMs: Number(movement.updated_at_ms || 0)
  };
}

function placementShardId(nodeId, role, layers) {
  return `${nodeId}:${role}:layers-${layers.join("-") || "unknown"}`;
}

function movementsForPlacementShard(movements, nodeId, role, layers) {
  const layerSet = new Set(layers.map(Number));
  return movements.filter(movement => {
    if (movement.role !== role) return false;
    const matchesLayer = Array.from(layerSet).some(layer => movement.shardId.indexOf(`:layer-${layer}:`) >= 0);
    return matchesLayer && (movement.sourceNode === nodeId || movement.destinationNode === nodeId || !movement.destinationNode);
  });
}

function placementNeuronCount(layers, layerCounts, fallback) {
  if (!layers.length) return Number(fallback || 0);
  const known = layers.every(layer => Object.prototype.hasOwnProperty.call(layerCounts, layer) || Object.prototype.hasOwnProperty.call(layerCounts, String(layer)));
  if (!known) return 0;
  return layers.reduce((sum, layer) => sum + Number(layerCounts[layer] || layerCounts[String(layer)] || 0), 0);
}

function placementNeuronCountKnown(layers, layerCounts) {
  if (!layers.length) return false;
  return layers.every(layer => Object.prototype.hasOwnProperty.call(layerCounts, layer) || Object.prototype.hasOwnProperty.call(layerCounts, String(layer)));
}

function placementNeuronTotals(distribution) {
  const activeCounts = new Map();
  const backupCounts = new Map();
  (Array.isArray(distribution) ? distribution : []).forEach(entry => {
    const counts = entry && entry.layer_neuron_counts && typeof entry.layer_neuron_counts === "object"
      ? entry.layer_neuron_counts
      : {};
    (Array.isArray(entry && entry.layers) ? entry.layers : []).forEach(layer => {
      const value = Number(Object.prototype.hasOwnProperty.call(counts, layer) ? counts[layer] : counts[String(layer)]);
      if (Number.isFinite(value) && value >= 0) activeCounts.set(Number(layer), Math.max(activeCounts.get(Number(layer)) || 0, value));
    });
    (Array.isArray(entry && entry.backup_layers) ? entry.backup_layers : []).forEach(layer => {
      const value = Number(Object.prototype.hasOwnProperty.call(counts, layer) ? counts[layer] : counts[String(layer)]);
      if (Number.isFinite(value) && value >= 0) backupCounts.set(Number(layer), Math.max(backupCounts.get(Number(layer)) || 0, value));
    });
  });
  return {
    active: Array.from(activeCounts.values()).reduce((sum, value) => sum + value, 0),
    backup: Array.from(backupCounts.values()).reduce((sum, value) => sum + value, 0),
    activeKnown: activeCounts.size > 0,
    backupKnown: backupCounts.size > 0 || (Array.isArray(distribution) && distribution.every(entry => !(entry && entry.backup_layers && entry.backup_layers.length)))
  };
}

function fillPlacementRoundedRect(ctx, x, y, width, height, radius) {
  if (typeof ctx.roundRect === "function") {
    ctx.beginPath();
    ctx.roundRect(x, y, width, height, radius);
    return;
  }
  const r = Math.min(radius, width / 2, height / 2);
  ctx.beginPath();
  ctx.moveTo(x + r, y);
  ctx.lineTo(x + width - r, y);
  ctx.quadraticCurveTo(x + width, y, x + width, y + r);
  ctx.lineTo(x + width, y + height - r);
  ctx.quadraticCurveTo(x + width, y + height, x + width - r, y + height);
  ctx.lineTo(x + r, y + height);
  ctx.quadraticCurveTo(x, y + height, x, y + height - r);
  ctx.lineTo(x, y + r);
  ctx.quadraticCurveTo(x, y, x + r, y);
  ctx.closePath();
}

function renderPlacement() {
  if (!placementCanvas || !placementCtx || !placementSurface || placementSurface.hidden) return;
  const model = buildPlacementModel();
  state.placement.model = model;
  const ctx = placementCtx;
  const width = Math.max(720, placementCanvas.clientWidth || 720);
  const height = 520;
  const scale = Math.max(1, window.devicePixelRatio || 1);
  placementCanvas.width = Math.round(width * scale);
  placementCanvas.height = Math.round(height * scale);
  ctx.setTransform(scale, 0, 0, scale, 0, 0);
  ctx.clearRect(0, 0, width, height);
  ctx.fillStyle = "rgba(10, 19, 25, 0.56)";
  ctx.fillRect(0, 0, width, height);
  state.placement.hitTargets = [];
  if (!model || !model.nodes.length) {
    if (placementEmptyEl) placementEmptyEl.hidden = false;
    if (placementSummaryEl) placementSummaryEl.textContent = "No placement is currently reported";
    if (placementTableEl) placementTableEl.innerHTML = "";
    return;
  }
  if (placementEmptyEl) placementEmptyEl.hidden = true;
  const nodeWidth = Math.max(205, Math.min(280, (width - 40) / model.nodes.length - 14));
  const gap = model.nodes.length > 1 ? (width - 40 - nodeWidth * model.nodes.length) / (model.nodes.length - 1) : 0;
  const camera = state.placement.camera;
  const zoom = Math.max(0.5, Math.min(3, Number(camera.zoom) || 1));
  const rotation = Number(camera.rotation) || 0;
  const centerX = width / 2;
  const centerY = height / 2;
  const nodeCenters = new Map();
  ctx.save();
  ctx.translate(centerX + Number(camera.offsetX || 0), centerY + Number(camera.offsetY || 0));
  ctx.rotate(rotation);
  ctx.scale(zoom, zoom);
  ctx.translate(-centerX, -centerY);
  ctx.font = "12px system-ui, sans-serif";
  model.nodes.forEach((node, index) => {
    const x = 20 + index * (nodeWidth + gap);
    const y = 28;
    const cardHeight = Math.min(485, 105 + node.shards.length * 126);
    nodeCenters.set(node.id, { x: x + nodeWidth / 2, y: y + cardHeight / 2 });
    ctx.fillStyle = "rgba(38, 56, 70, 0.94)";
    ctx.strokeStyle = "rgba(255,255,255,0.18)";
    ctx.lineWidth = 1;
    fillPlacementRoundedRect(ctx, x, y, nodeWidth, cardHeight, 12); ctx.fill(); ctx.stroke();
    ctx.fillStyle = "#fff";
    ctx.fillText(`Node ${node.id}`, x + 12, y + 23);
    ctx.fillStyle = "#bfcbd1";
    ctx.fillText(String(node.host || node.address || "unknown host").slice(0, 34), x + 12, y + 42);
    ctx.fillStyle = "#78d7aa";
    ctx.fillText(node.cpu == null ? "CPU: n/a" : `CPU: ${node.cpu.toFixed(1)}%`, x + 12, y + 61);
    node.shards.forEach((shard, shardIndex) => {
      const sy = y + 78 + shardIndex * 126;
      const score = Number(shard.score) || 0;
      const selected = state.placement.selectedShardIds.has(shard.id);
      const moving = (shard.movements || []).some(movement => movement.phase === "moving");
      const considering = !moving && (shard.movements || []).some(movement => movement.phase === "considering");
      ctx.fillStyle = placementActivityColor(score);
      fillPlacementRoundedRect(ctx, x + 10, sy, nodeWidth - 20, shard.hierarchical ? 106 : 88, 8); ctx.fill();
      ctx.strokeStyle = selected ? "#fff0a8" : moving ? "#b889ff" : considering ? "#ffd37a" : shard.role === "backup" ? "#69b7c9" : "rgba(16,32,42,0.35)";
      ctx.lineWidth = selected ? 3 : 2;
      if (considering) ctx.setLineDash([6, 4]);
      fillPlacementRoundedRect(ctx, x + 10, sy, nodeWidth - 20, shard.hierarchical ? 106 : 88, 8); ctx.stroke();
      ctx.setLineDash([]);
      ctx.fillStyle = "#10202a";
      ctx.fillText(shard.hierarchical
        ? `${shard.role === "backup" ? "Backup" : "Area shard"} ${shard.parentShardId || shard.id}`
        : `${shard.role === "backup" ? "Backup" : "Shard"} ${shard.id.split(":")[0]}`, x + 18, sy + 18);
      const layers = shard.layers.length ? shard.layers.join(", ") : "unreported";
      ctx.fillText(shard.hierarchical
        ? `group ${shard.groupId || "unreported"} · area ${shard.areaLabel || shard.areaId} · layers ${layers}`
        : `layers: ${layers}`, x + 18, sy + 36);
      if (shard.hierarchical) {
        ctx.fillText(`sub-shards: ${shard.subShardCount} · latency: ${shard.latencyUs ? `${shard.latencyUs}µs` : "unreported"}`, x + 18, sy + 52);
      }
      const neuronLabel = shard.neuronCountKnown === false
        ? (shard.neuronCountEstimated ? `~${shard.neuronCount || 0} estimated` : "unreported")
        : `${shard.neuronCount || 0}`;
      ctx.fillText(`${shard.active || 0}/${shard.total || shard.neuronCount || 0} active · ${neuronLabel} neurons`, x + 18, sy + (shard.hierarchical ? 68 : 54));
      ctx.fillStyle = "rgba(16,32,42,0.35)";
      const barY = sy + (shard.hierarchical ? 80 : 66);
      ctx.fillRect(x + 18, barY, nodeWidth - 36, 6);
      ctx.fillStyle = "#10202a";
      ctx.fillRect(x + 18, barY, (nodeWidth - 36) * score, 6);
      const movement = (shard.movements || [])[0];
      if (movement) {
        ctx.fillStyle = movement.phase === "moving" ? "#eadcff" : "#fff0b3";
        ctx.fillText(`${movement.phase === "moving" ? "Moving" : "Considering"} ${movement.sourceNode || "?"} → ${movement.destinationNode || "candidate"}`, x + 18, sy + (shard.hierarchical ? 99 : 82));
      } else if (shard.hierarchical) {
        ctx.fillStyle = "#10202a";
        ctx.fillText(String(shard.source || "hierarchical telemetry").slice(0, 36), x + 18, sy + 99);
      }
      state.placement.hitTargets.push({ id: shard.id, rect: { x: x + 10, y: sy, width: nodeWidth - 20, height: shard.hierarchical ? 106 : 88 } });
    });
  });
  (model.movements || []).forEach(movement => {
    const from = nodeCenters.get(movement.sourceNode);
    const to = nodeCenters.get(movement.destinationNode);
    if (!from || !to || movement.sourceNode === movement.destinationNode) return;
    ctx.beginPath();
    ctx.moveTo(from.x, from.y);
    ctx.lineTo(to.x, to.y);
    ctx.strokeStyle = movement.phase === "moving" ? "rgba(184,137,255,0.9)" : "rgba(255,211,122,0.8)";
    ctx.lineWidth = movement.phase === "moving" ? 3 : 2;
    if (movement.phase === "considering") ctx.setLineDash([7, 5]);
    ctx.stroke();
    ctx.setLineDash([]);
  });
  ctx.restore();
  const activeTotalLabel = model.activeNeuronTotalKnown ? `${Number(model.activeNeuronTotal || 0)} active` : "active unreported";
  const backupTotalLabel = model.backupNeuronTotalKnown ? `${Number(model.backupNeuronTotal || 0)} redundant` : "redundant unreported";
  const configuredTotalLabel = Number(model.configuredNeuronTotal || 0) > 0 ? ` / configured ${Number(model.configuredNeuronTotal)}` : "";
  const hierarchyLabel = model.hierarchical
    ? ` · ${model.areaShardCount} area shards · ${model.layerCount} layers · ${model.subShardCount} sub-shards`
    : "";
  if (placementSummaryEl) placementSummaryEl.textContent = `${model.networkId} · ${model.nodes.length} hosts · ${model.nodes.reduce((sum, node) => sum + node.shards.length, 0)} placement groups${hierarchyLabel} · ${activeTotalLabel}${configuredTotalLabel} · ${backupTotalLabel} · ${model.sourceLabel}${Number.isFinite(Number(model.step)) ? ` · step ${model.step}` : ""}`;
  if (placementTableEl) {
    placementTableEl.innerHTML = model.nodes.flatMap(node => node.shards.map(shard => {
      const selected = state.placement.selectedShardIds.has(shard.id) ? " selected" : "";
      const moving = (shard.movements || []).length ? " moving" : "";
      const phase = (shard.movements || [])[0];
      const neuronLabel = shard.neuronCountKnown === false
        ? (shard.neuronCountEstimated ? `~${Number(shard.neuronCount || 0)} estimated` : "unreported")
        : `${Number(shard.neuronCount || 0)}`;
      const hierarchy = shard.hierarchical
        ? ` · area ${escapeHtml(shard.areaLabel || String(Number(shard.areaId || 0)))} · ${Number(shard.subShardCount || 0)} sub-shards · group ${escapeHtml(shard.groupId || "unreported")}`
        : "";
      return `<div class="placement-row${selected}${moving}"><strong>${escapeHtml(node.id)} / ${escapeHtml(shard.role || "active")}</strong><br/><small>${escapeHtml(node.host || "unknown host")} · layers ${escapeHtml(shard.layers.join(", ") || "unreported")}${hierarchy} · ${neuronLabel} neurons · ${Number(shard.score || 0) * 100 | 0}% activity${phase ? ` · ${escapeHtml(phase.phase)}` : ""}</small></div>`;
    })).join("");
  }
  const detail = model.nodes.flatMap(node => node.shards.map(shard => ({ node, shard }))).find(item => item.shard.id === state.placement.detailShardId);
  if (placementDetailEl) {
    placementDetailEl.hidden = !detail;
    if (detail) {
      const movements = detail.shard.movements || [];
      const neuronLabel = detail.shard.neuronCountKnown === false
        ? (detail.shard.neuronCountEstimated ? `~${Number(detail.shard.neuronCount || 0)} estimated` : "unreported")
        : `${Number(detail.shard.neuronCount || 0)}`;
      const hierarchyDetail = detail.shard.hierarchical
        ? `<br/>Area: ${escapeHtml(detail.shard.areaLabel || String(Number(detail.shard.areaId || 0)))} (${Number(detail.shard.areaId || 0)}) · group: ${escapeHtml(detail.shard.groupId || "unreported")} · sub-shards: ${Number(detail.shard.subShardCount || 0)}<br/>Sub-shard IDs: ${escapeHtml((detail.shard.subShardIds || []).join(", ") || "unreported")}<br/>Latency to group anchor: ${detail.shard.latencyUs ? `${detail.shard.latencyUs}µs` : "unreported"}`
        : "";
      placementDetailEl.innerHTML = `<strong>${escapeHtml(detail.shard.id)}</strong> · ${escapeHtml(detail.shard.role || "active")}<br/>Host: ${escapeHtml(detail.node.host || "unknown")}<br/>Layers: ${escapeHtml(detail.shard.layers.join(", ") || "unreported")}${hierarchyDetail}<br/>Neurons: ${neuronLabel} · activity: ${Number(detail.shard.score || 0) * 100 | 0}%${movements.length ? `<br/>Automation: ${escapeHtml(movements.map(movement => `${movement.phase} (${movement.sourceNode || "?"} → ${movement.destinationNode || "candidate"})`).join("; "))}` : ""}`;
    }
  }
}

function placementPointerToWorld(event) {
  const rect = placementCanvas.getBoundingClientRect();
  const width = placementCanvas.clientWidth || 720;
  const height = 520;
  const camera = state.placement.camera;
  const dx = (event.clientX - rect.left - width / 2 - Number(camera.offsetX || 0)) / Math.max(0.5, Number(camera.zoom) || 1);
  const dy = (event.clientY - rect.top - height / 2 - Number(camera.offsetY || 0)) / Math.max(0.5, Number(camera.zoom) || 1);
  const cos = Math.cos(Number(camera.rotation) || 0);
  const sin = Math.sin(Number(camera.rotation) || 0);
  return { x: width / 2 + dx * cos + dy * sin, y: height / 2 - dx * sin + dy * cos };
}

function placementHitTarget(event) {
  const point = placementPointerToWorld(event);
  return state.placement.hitTargets.slice().reverse().find(target => point.x >= target.rect.x && point.x <= target.rect.x + target.rect.width && point.y >= target.rect.y && point.y <= target.rect.y + target.rect.height);
}

function syncPlacementSelection() {
  const model = state.placement.model;
  const selectedLayers = new Set();
  if (model) {
    model.nodes.forEach(node => node.shards.forEach(shard => {
      if (state.placement.selectedShardIds.has(shard.id)) shard.layers.forEach(layer => selectedLayers.add(Number(layer)));
    }));
  }
  state.placement.selectedLayers = selectedLayers;
  drawNetwork();
}

function selectPlacementShard(shardId, additive) {
  if (!additive) state.placement.selectedShardIds.clear();
  if (additive && state.placement.selectedShardIds.has(shardId)) state.placement.selectedShardIds.delete(shardId);
  else state.placement.selectedShardIds.add(shardId);
  syncPlacementSelection();
  renderPlacement();
}

function zoomPlacementToShard(shardId) {
  const target = state.placement.hitTargets.find(item => item.id === shardId);
  if (!target) return;
  const width = placementCanvas.clientWidth || 720;
  const height = 520;
  const nextZoom = 1.8;
  const world = { x: target.rect.x + target.rect.width / 2, y: target.rect.y + target.rect.height / 2 };
  const dx = (world.x - width / 2) * nextZoom;
  const dy = (world.y - height / 2) * nextZoom;
  const cos = Math.cos(state.placement.camera.rotation || 0);
  const sin = Math.sin(state.placement.camera.rotation || 0);
  state.placement.camera.zoom = nextZoom;
  state.placement.camera.offsetX = -(dx * cos - dy * sin);
  state.placement.camera.offsetY = -(dx * sin + dy * cos);
}

function attachPlacementControls() {
  if (!placementCanvas) return;
  placementCanvas.addEventListener("pointerdown", event => {
    if (event.button !== 0) return;
    state.placement.drag = { x: event.clientX, y: event.clientY, moved: false, rotate: Boolean(event.ctrlKey || event.metaKey) };
    if (typeof placementCanvas.setPointerCapture === "function") placementCanvas.setPointerCapture(event.pointerId);
  });
  placementCanvas.addEventListener("pointermove", event => {
    const drag = state.placement.drag;
    if (!drag) return;
    const dx = event.clientX - drag.x;
    const dy = event.clientY - drag.y;
    if (Math.abs(dx) + Math.abs(dy) < 2) return;
    drag.moved = true;
    drag.x = event.clientX;
    drag.y = event.clientY;
    if (drag.rotate) state.placement.camera.rotation += dx * 0.006;
    else {
      state.placement.camera.offsetX += dx;
      state.placement.camera.offsetY += dy;
    }
    renderPlacement();
  });
  placementCanvas.addEventListener("pointerup", event => {
    const drag = state.placement.drag;
    state.placement.drag = null;
    if (typeof placementCanvas.releasePointerCapture === "function") placementCanvas.releasePointerCapture(event.pointerId);
    if (!drag || drag.moved) return;
    const target = placementHitTarget(event);
    if (target) selectPlacementShard(target.id, Boolean(event.ctrlKey || event.metaKey));
  });
  placementCanvas.addEventListener("pointercancel", () => { state.placement.drag = null; });
  placementCanvas.addEventListener("dblclick", event => {
    const target = placementHitTarget(event);
    if (!target) return;
    state.placement.detailShardId = target.id;
    selectPlacementShard(target.id, false);
    zoomPlacementToShard(target.id);
    renderPlacement();
  });
  placementCanvas.addEventListener("wheel", event => {
    event.preventDefault();
    const factor = event.deltaY < 0 ? 1.12 : 0.89;
    state.placement.camera.zoom = Math.max(0.5, Math.min(3, state.placement.camera.zoom * factor));
    renderPlacement();
  }, { passive: false });
  if (placementResetViewBtn) placementResetViewBtn.addEventListener("click", () => {
    state.placement.camera = { zoom: 1, offsetX: 0, offsetY: 0, rotation: 0 };
    state.placement.detailShardId = null;
    renderPlacement();
  });
}

function setSurfaceTab(name) {
  const placement = name === "placement";
  const fpv = name === "fpv";
  const neuro = name === "neuro";
  state.placement.visible = placement;
  state.fpv.visible = fpv;
  surfaceTabs.forEach(tab => tab.classList.toggle("active", tab.dataset.surfaceTab === name));
  if (dashboardSurface) dashboardSurface.hidden = placement || fpv || neuro;
  if (placementSurface) placementSurface.hidden = !placement;
  if (fpvSurface) fpvSurface.hidden = !fpv;
  const neuroSurface = document.getElementById("neuro-surface");
  if (neuroSurface) neuroSurface.hidden = !neuro;
  if (neuro && window.NeuroExplorer) window.NeuroExplorer.show();
  if (placement) renderPlacement();
  if (fpv) {
    drawFpvMap();
    loadFpvJobs();
    if (!state.fpv.scene || state.fpv.sourceKey !== sourceRequestKey(activeSource())) loadFpvProjection();
  }
}

function fpvActiveNodeIds(scene) {
  const activity = state.activity || {};
  const sensoryActive = ((activity.sensory && activity.sensory.indices) || []).length > 0;
  const outputActive = ((activity.output && activity.output.indices) || []).length > 0;
  const activeHiddenLayers = new Set((activity.hidden || []).flatMap((layer, index) =>
    ((layer && layer.indices) || []).length ? [index] : []));
  return (scene.nodes || []).filter(node => {
    const role = String(node.role || "").toLowerCase();
    return (role === "sensory" && sensoryActive) || (role === "output" && outputActive) ||
      (role === "hidden" && activeHiddenLayers.has(Number(node.layer)));
  }).map(node => node.id);
}

function fpvScene() {
  if (state.fpv.scene && state.fpv.sourceKey === sourceRequestKey(activeSource())) return state.fpv.scene;
  const views = state.snapshot && state.snapshot.display_snapshots;
  if (!views || typeof views !== "object") return null;
  return views.anatomical || views.Anatomical || Object.values(views)[0] || null;
}

async function loadFpvProjection() {
  const source = activeSource();
  if (!source) return;
  if (state.fpv.loadingProjection) {
    state.fpv.reloadProjectionAfterLoad = true;
    return;
  }
  if (state.authMode !== "none" && (!state.user || !hasAarnnObserveAccess())) {
    fpvSourceStatus.textContent = "AARNN observation access is required to plan a route.";
    return;
  }
  const sourceKey = sourceRequestKey(source);
  const detail = Math.max(512, Math.min(4096, Number(fpvDetail && fpvDetail.value || 4096)));
  const edgeBudget = Math.min(8192, detail * 2);
  state.fpv.loadingProjection = true;
  fpvSourceStatus.textContent = `Loading bounded network overview (${detail.toLocaleString()} neuron detail)…`;
  try {
    let url;
    if (source.kind === "workspace") {
      url = buildWorkspaceApiUrl(source.workspace, "/snapshot", {
        projection: "display", display_mode: "anatomical", max_nodes: detail, max_edges: edgeBudget
      });
    } else {
      url = `/api/snapshot?addr=${encodeURIComponent(source.addr)}&network_id=${encodeURIComponent(source.networkId)}&projection=display&display_mode=anatomical&max_nodes=${detail}&max_edges=${edgeBudget}`;
      if (source.nodeId) url += `&node_id=${encodeURIComponent(source.nodeId)}`;
    }
    const response = source.kind === "workspace"
      ? await fetchWorkspaceDisplayProjection(url, {
          onBusyRetry: ({ attempt, maxRetries, delayMs }) => {
            if (sourceKey === sourceRequestKey(activeSource())) {
              fpvSourceStatus.textContent = `Workspace projection is busy; retry ${attempt}/${maxRetries} in ${Math.ceil(delayMs / 1000)}s…`;
            }
          }
        })
      : await fetch(url);
    if (!response.ok) throw new Error((await response.json().catch(() => ({}))).error || `Projection request failed (${response.status})`);
    const data = await response.json();
    const views = data.display_snapshots;
    const scene = views && (views.anatomical || views.Anatomical || Object.values(views)[0]);
    if (!scene || !Array.isArray(scene.nodes) || scene.nodes.length < 2) {
      throw new Error("The selected network has no usable spatial display projection yet.");
    }
    if (sourceKey !== sourceRequestKey(activeSource()) ||
        detail !== Number(fpvDetail && fpvDetail.value || 4096)) return;
    state.fpv.scene = scene;
    state.fpv.activeNodeIds = fpvActiveNodeIds(scene);
    state.fpv.waypoints = [];
    state.fpv.waypointStages = [];
    state.fpv.selectedWaypointIndex = -1;
    state.fpv.sourceKey = sourceKey;
    fpvSourceStatus.textContent = `${source.networkId}: ${scene.nodes.length.toLocaleString()} sampled neurons${scene.coverage && scene.coverage.truncated ? " · overview is sampled" : " · projection complete"}`;
    drawFpvMap();
  } catch (error) {
    state.fpv.scene = null;
    state.fpv.waypoints = [];
    state.fpv.waypointStages = [];
    state.fpv.selectedWaypointIndex = -1;
    fpvSourceStatus.textContent = error && error.message ? error.message : "Could not load network overview.";
    drawFpvMap();
  } finally {
    state.fpv.loadingProjection = false;
    if (state.fpv.reloadProjectionAfterLoad) {
      state.fpv.reloadProjectionAfterLoad = false;
      const nextSource = activeSource();
      const nextDetail = Number(fpvDetail && fpvDetail.value || 4096);
      if (nextSource && (sourceKey !== sourceRequestKey(nextSource) || detail !== nextDetail || !state.fpv.scene)) {
        loadFpvProjection();
      }
    }
  }
}

function addFpvWaypointFromPointer(event) {
  const scene = fpvScene();
  if (!scene || !fpvCanvas) return;
  if (state.fpv.waypoints.length >= 512) {
    if (fpvJobFeedback) fpvJobFeedback.textContent = "A camera route can contain at most 512 waypoints.";
    return;
  }
  const bounds = fpvCanvas.getBoundingClientRect();
  const x = (event.clientX - bounds.left) * fpvCanvas.width / Math.max(1, bounds.width);
  const y = (event.clientY - bounds.top) * fpvCanvas.height / Math.max(1, bounds.height);
  const node = scene.nodes.map(candidate => {
    const position = candidate.position_mm || { x: 0, y: 0, z: 0 };
    return { candidate, x: Number(position.x) || 0, y: Number(position.y) || 0, z: Number(position.z) || 0 };
  });
  const minX = Math.min(...node.map(point => point.x));
  const maxX = Math.max(...node.map(point => point.x));
  const rawY = node.map(point => point.y);
  const useZ = Math.max(...rawY) - Math.min(...rawY) < 1e-5 && node.some(point => Math.abs(point.z) > 1e-5);
  const yValues = node.map(point => useZ ? point.z : point.y);
  let minY = Math.min(...yValues), maxY = Math.max(...yValues);
  let xLow = minX, xHigh = maxX;
  if (xHigh - xLow < 1e-6) { xLow -= 1; xHigh += 1; }
  if (maxY - minY < 1e-6) { minY -= 1; maxY += 1; }
  const margin = 34;
  const scale = Math.min((fpvCanvas.width - margin * 2) / (xHigh - xLow), (fpvCanvas.height - margin * 2) / (maxY - minY));
  const offsetX = (fpvCanvas.width - margin * 2 - (xHigh - xLow) * scale) / 2;
  const offsetY = (fpvCanvas.height - margin * 2 - (maxY - minY) * scale) / 2;
  let nearest = null;
  let nearestDistance = 18 * (fpvCanvas.width / Math.max(1, bounds.width));
  node.forEach((point, index) => {
    const sx = margin + (point.x - xLow) * scale + offsetX;
    const sy = fpvCanvas.height - margin - (yValues[index] - minY) * scale - offsetY;
    const distance = Math.hypot(sx - x, sy - y);
    if (distance < nearestDistance) { nearestDistance = distance; nearest = point.candidate; }
  });
  if (!nearest) {
    if (fpvJobFeedback) fpvJobFeedback.textContent = "Click close to a sampled neuron to add a camera waypoint.";
    return;
  }
  const id = displayIdKey(nearest.id);
  if (id) {
    state.fpv.waypoints.push(id);
    state.fpv.waypointStages.push({
      automatic: Boolean(fpvStageAutoInput && fpvStageAutoInput.checked),
      stage: Math.max(1, Math.min(9, Number(fpvStageInput && fpvStageInput.value) || 5)),
      zoom: Math.max(0.2, Math.min(4, Number(fpvZoom && fpvZoom.value) || 1))
    });
    state.fpv.selectedWaypointIndex = state.fpv.waypoints.length - 1;
    syncFpvWaypointControls();
    if (fpvJobFeedback) fpvJobFeedback.textContent = `${state.fpv.waypoints.length} camera waypoint${state.fpv.waypoints.length === 1 ? "" : "s"} plotted.`;
    drawFpvMap();
  }
}

function drawFpvMap() {
  if (!fpvCanvas || !fpvCtx || !fpvSurface || fpvSurface.hidden) return;
  const scene = fpvScene();
  const ctx = fpvCtx;
  const width = fpvCanvas.width;
  const height = fpvCanvas.height;
  ctx.clearRect(0, 0, width, height);
  ctx.fillStyle = "#09141c";
  ctx.fillRect(0, 0, width, height);
  if (!scene || !Array.isArray(scene.nodes) || !scene.nodes.length) {
    if (fpvMapEmpty) fpvMapEmpty.hidden = false;
    if (fpvSubmitBtn) fpvSubmitBtn.disabled = true;
    return;
  }
  if (fpvMapEmpty) fpvMapEmpty.hidden = true;
  const nodes = scene.nodes;
  const positions = nodes.map(node => node.position_mm || { x: 0, y: 0, z: 0 });
  const spreadY = Math.max(...positions.map(point => Number(point.y) || 0)) - Math.min(...positions.map(point => Number(point.y) || 0));
  const useZ = spreadY < 1e-5 && positions.some(point => Math.abs(Number(point.z) || 0) > 1e-5);
  const values = positions.map((point, index) => ({
    node: nodes[index],
    x: Number(point.x) || 0,
    y: useZ ? (Number(point.z) || 0) : (Number(point.y) || 0)
  }));
  let minX = Math.min(...values.map(point => point.x));
  let maxX = Math.max(...values.map(point => point.x));
  let minY = Math.min(...values.map(point => point.y));
  let maxY = Math.max(...values.map(point => point.y));
  if (maxX - minX < 1e-6) { minX -= 1; maxX += 1; }
  if (maxY - minY < 1e-6) { minY -= 1; maxY += 1; }
  const margin = 34;
  const scale = Math.min((width - margin * 2) / (maxX - minX), (height - margin * 2) / (maxY - minY));
  const pointById = new Map();
  values.forEach((point, index) => {
    point.sx = margin + (point.x - minX) * scale + (width - margin * 2 - (maxX - minX) * scale) / 2;
    point.sy = height - margin - (point.y - minY) * scale - (height - margin * 2 - (maxY - minY) * scale) / 2;
    pointById.set(displayIdKey(point.node.id), point);
  });
  const active = new Set((state.fpv.activeNodeIds || []).map(displayIdKey));
  const edgeStep = Math.max(1, Math.ceil((scene.edges || []).length / 5000));
  ctx.lineWidth = 0.65;
  ctx.strokeStyle = "rgba(102, 151, 174, 0.12)";
  (scene.edges || []).filter((_, index) => index % edgeStep === 0).forEach(edge => {
    const from = pointById.get(displayIdKey(edge.source));
    const to = pointById.get(displayIdKey(edge.target));
    if (!from || !to) return;
    ctx.beginPath(); ctx.moveTo(from.sx, from.sy); ctx.lineTo(to.sx, to.sy); ctx.stroke();
  });
  if (state.fpv.waypoints.length > 1) {
    ctx.beginPath();
    state.fpv.waypoints.forEach((id, index) => {
      const point = pointById.get(id);
      if (!point) return;
      if (index === 0) ctx.moveTo(point.sx, point.sy); else ctx.lineTo(point.sx, point.sy);
    });
    ctx.strokeStyle = "#ffba66"; ctx.lineWidth = 2.5; ctx.stroke();
  }
  const waypointIndex = new Map(state.fpv.waypoints.map((id, index) => [id, index + 1]));
  values.forEach(point => {
    const id = displayIdKey(point.node.id);
    const routeIndex = waypointIndex.get(id);
    const radius = routeIndex ? 5.2 : (active.has(id) ? 3.1 : 1.8);
    ctx.beginPath(); ctx.arc(point.sx, point.sy, radius, 0, Math.PI * 2);
    ctx.fillStyle = routeIndex ? "#ffba66" : active.has(id) ? "#65e0a9" : "rgba(153, 186, 201, 0.72)";
    ctx.fill();
    if (routeIndex) {
      ctx.fillStyle = "#09141c"; ctx.font = "bold 8px system-ui"; ctx.textAlign = "center"; ctx.textBaseline = "middle";
      ctx.fillText(String(routeIndex), point.sx, point.sy + 0.5);
    }
  });
  if (fpvSubmitBtn) fpvSubmitBtn.disabled = state.fpv.waypoints.length < 2;
}

async function loadFpvJobs() {
  if (!fpvJobsEl || state.fpv.loadingJobs || (state.authMode !== "none" && !state.user)) return;
  state.fpv.loadingJobs = true;
  try {
    const response = await fetch("/api/fpv/jobs");
    if (!response.ok) throw new Error((await response.json().catch(() => ({}))).error || `Could not load jobs (${response.status})`);
    const data = await response.json();
    state.fpv.jobs = Array.isArray(data.jobs) ? data.jobs : [];
    renderFpvJobs();
  } catch (error) {
    if (fpvJobFeedback) fpvJobFeedback.textContent = error && error.message ? error.message : "Could not load render jobs.";
  } finally {
    state.fpv.loadingJobs = false;
  }
}

function renderFpvJobs() {
  if (!fpvJobsEl) return;
  if (!state.fpv.jobs.length) {
    fpvJobsEl.innerHTML = "<div class=\"panel-empty muted\">No render jobs yet.</div>";
    return;
  }
  fpvJobsEl.innerHTML = state.fpv.jobs.map(job => {
    const progress = job.frame_count ? Math.max(0, Math.min(100, Math.round(Number(job.completed_frames || 0) * 100 / Number(job.frame_count)))) : 0;
    const created = Number(job.created_at_ms) ? new Date(Number(job.created_at_ms)).toLocaleString() : "";
    const detail = `${Number(job.width)}×${Number(job.height)} · ${Number(job.frame_rate)} fps · ${Number(job.completed_frames)}/${Number(job.frame_count)} frames${job.error ? ` · ${job.error}` : ""}`;
    let action = "";
    if (job.video_ready) action = `<a class="btn ghost small" href="/api/fpv/jobs/${encodeURIComponent(job.job_id)}/video">Download MP4</a>`;
    else if (job.state === "failed") action = `<button class="secondary-btn" type="button" data-fpv-action="retry" data-job-id="${escapeHtml(job.job_id)}">Retry</button>`;
    else if (!["cancelled", "complete"].includes(job.state)) action = `<button class="secondary-btn" type="button" data-fpv-action="cancel" data-job-id="${escapeHtml(job.job_id)}">Cancel</button>`;
    return `<article class="fpv-job-card"><div><div class="fpv-job-title">${escapeHtml(job.network_id || "Network")}</div><div class="fpv-job-meta">${escapeHtml(job.job_id)} · ${escapeHtml(created)}</div></div><div><div class="fpv-job-meta">${escapeHtml(job.state)} · ${escapeHtml(detail)}</div><div class="fpv-progress"><span style="width:${progress}%"></span></div></div><div class="fpv-job-actions">${action}</div></article>`;
  }).join("");
}

function fpvTileQuery(source, region, nodeBudget = 4096, edgeBudget = 8192) {
  const query = {
    projection: "display", display_mode: "anatomical",
    max_nodes: nodeBudget, max_edges: edgeBudget,
    region_min_x: region.min.x, region_min_y: region.min.y, region_min_z: region.min.z,
    region_max_x: region.max.x, region_max_y: region.max.y, region_max_z: region.max.z
  };
  if (source.kind === "workspace") {
    return {
      url: buildWorkspaceApiUrl(source.workspace, "/snapshot", query),
      fetcher: fetchWorkspaceDisplayProjection
    };
  }
  const params = new URLSearchParams({
    addr: source.addr, network_id: source.networkId, ...query
  });
  if (source.nodeId) params.set("node_id", source.nodeId);
  return { url: `/api/snapshot?${params}`, fetcher: fetch };
}

async function captureFpvRouteTiles(source, overview) {
  const nodeById = new Map((overview.nodes || []).map(node => [displayIdKey(node.id), node]));
  const routeNodes = state.fpv.waypoints.map(id => nodeById.get(id)).filter(Boolean);
  if (routeNodes.length < 2) throw new Error("The plotted route no longer matches the current overview.");
  const positions = (overview.nodes || []).map(node => node.position_mm || { x: 0, y: 0, z: 0 });
  const coverage = overview.coverage && overview.coverage.region;
  const min = coverage && coverage.min ? coverage.min : {
    x: Math.min(...positions.map(point => Number(point.x) || 0)),
    y: Math.min(...positions.map(point => Number(point.y) || 0)),
    z: Math.min(...positions.map(point => Number(point.z) || 0))
  };
  const max = coverage && coverage.max ? coverage.max : {
    x: Math.max(...positions.map(point => Number(point.x) || 0)),
    y: Math.max(...positions.map(point => Number(point.y) || 0)),
    z: Math.max(...positions.map(point => Number(point.z) || 0))
  };
  const span = Math.max(Number(max.x) - Number(min.x), Number(max.y) - Number(min.y), Number(max.z) - Number(min.z), 1);
  const tileHalf = Math.max(span / (12 * Math.max(0.2, Number(fpvZoom && fpvZoom.value || 1))), 0.05);
  const tileCount = Math.min(16, routeNodes.length);
  const centers = Array.from({ length: tileCount }, (_, index) => {
    const routeIndex = tileCount === 1 ? 0 : Math.round(index * (routeNodes.length - 1) / (tileCount - 1));
    return routeNodes[routeIndex].position_mm;
  });
  const tileScenes = [];
  for (let offset = 0; offset < centers.length; offset += 4) {
    const batch = centers.slice(offset, offset + 4);
    const loaded = await Promise.all(batch.map(async center => {
      const region = {
        min: { x: Number(center.x) - tileHalf, y: Number(center.y) - tileHalf, z: Number(center.z) - tileHalf },
        max: { x: Number(center.x) + tileHalf, y: Number(center.y) + tileHalf, z: Number(center.z) + tileHalf }
      };
      const request = fpvTileQuery(source, region);
      const response = await request.fetcher(request.url);
      if (!response.ok) throw new Error((await response.json().catch(() => ({}))).error || `Spatial tile request failed (${response.status})`);
      const data = await response.json();
      const views = data.display_snapshots;
      const tile = views && (views.anatomical || views.Anatomical || Object.values(views)[0]);
      if (!tile || !Array.isArray(tile.nodes)) throw new Error("The server returned an invalid spatial tile.");
      return tile;
    }));
    tileScenes.push(...loaded);
  }

  const nodes = new Map();
  routeNodes.forEach(node => nodes.set(displayIdKey(node.id), node));
  tileScenes.forEach(tile => (tile.nodes || []).forEach(node => {
    if (nodes.size < 65536 || nodes.has(displayIdKey(node.id))) nodes.set(displayIdKey(node.id), node);
  }));
  const selectedNodes = Array.from(nodes.values());
  const visible = new Set(selectedNodes.map(node => displayIdKey(node.id)));
  const mergeRecords = (key, identity) => {
    const records = new Map();
    tileScenes.forEach(tile => (tile[key] || []).forEach(item => records.set(identity(item), item)));
    return Array.from(records.values());
  };
  const edges = mergeRecords("edges", edge => `${displayIdKey(edge.source)}:${displayIdKey(edge.target)}:${edge.kind || ""}`)
    .filter(edge => visible.has(displayIdKey(edge.source)) && visible.has(displayIdKey(edge.target)));
  const paths = mergeRecords("paths", path => displayIdKey(path.id))
    .filter(path => visible.has(displayIdKey(path.owner)));
  const markers = mergeRecords("markers", marker => displayIdKey(marker.id))
    .filter(marker => visible.has(displayIdKey(marker.owner)));
  return {
    ...overview,
    nodes: selectedNodes,
    edges,
    paths,
    markers,
    coverage: {
      ...overview.coverage,
      complete: tileScenes.every(tile => tile.coverage && tile.coverage.complete),
      truncated: tileScenes.some(tile => !tile.coverage || tile.coverage.truncated),
      volumetric_clearance_verified: tileScenes.length > 0 && tileScenes.every(tile =>
        tile.coverage && tile.coverage.volumetric_clearance_verified === true),
      contact_set_verified: tileScenes.length > 0 && tileScenes.every(tile =>
        tile.coverage && tile.coverage.contact_set_verified === true)
    }
  };
}

async function submitFpvJob() {
  const scene = fpvScene();
  if (!scene || state.fpv.waypoints.length < 2) {
    if (fpvJobFeedback) fpvJobFeedback.textContent = "Choose at least two route waypoints first.";
    return;
  }
  const source = activeSource();
  const [width, height] = String(fpvResolution && fpvResolution.value || "1280x720").split("x").map(Number);
  const frameRate = Math.max(1, Number(fpvFrameRate && fpvFrameRate.value || 30));
  const frameCount = Math.max(1, Number(fpvDuration && fpvDuration.value || 20) * frameRate);
  const scratchBytes = width * height * 3 * frameCount;
  if (scratchBytes > 8 * 1024 * 1024 * 1024) {
    if (fpvJobFeedback) fpvJobFeedback.textContent = "That duration and resolution exceed the 8 GiB temporary frame-storage limit. Choose a shorter or smaller render.";
    return;
  }
  if (fpvSubmitBtn) fpvSubmitBtn.disabled = true;
  if (fpvJobFeedback) fpvJobFeedback.textContent = "Loading route-specific spatial tiles…";
  try {
    const renderScene = await captureFpvRouteTiles(source, scene);
    if (fpvJobFeedback) fpvJobFeedback.textContent = `Submitting render with ${renderScene.nodes.length.toLocaleString()} spatially selected neurons…`;
    const response = await fetch("/api/fpv/jobs", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        network_id: source && source.networkId || state.activeNetwork || "network",
        scene: renderScene,
        waypoint_ids: state.fpv.waypoints.map(key => {
          const node = renderScene.nodes.find(candidate => displayIdKey(candidate.id) === key);
          return node && node.id;
        }).filter(Boolean),
        active_node_ids: fpvFocusActive && fpvFocusActive.checked ? state.fpv.activeNodeIds : [],
        width, height, frame_rate: frameRate, frame_count: frameCount,
        zoom: Number(fpvZoom && fpvZoom.value || 1),
        auto_visualization_latency_ms: Number(state.visualization.latencyMs) || 16,
        visualization_policy_version: visualizationPolicy.version,
        visualization_keyframes: state.fpv.waypoints.map((waypointId, index) => ({
          waypoint_id: renderScene.nodes.find(node => displayIdKey(node.id) === waypointId).id,
          automatic: Boolean(state.fpv.waypointStages[index] && state.fpv.waypointStages[index].automatic),
          stage: Number(state.fpv.waypointStages[index] && state.fpv.waypointStages[index].stage) || 5,
          zoom: Number(state.fpv.waypointStages[index] && state.fpv.waypointStages[index].zoom) || 1
        })),
        focus_active_regions: Boolean(fpvFocusActive && fpvFocusActive.checked)
      })
    });
    const result = await response.json().catch(() => ({}));
    if (!response.ok) throw new Error(result.error || `Job submission failed (${response.status})`);
    if (fpvJobFeedback) fpvJobFeedback.textContent = `Render ${result.job_id} queued. You can leave this page; progress and the MP4 will be available when you return.`;
    await loadFpvJobs();
  } catch (error) {
    if (fpvJobFeedback) fpvJobFeedback.textContent = error && error.message ? error.message : "Could not submit render job.";
  } finally {
    drawFpvMap();
  }
}
function sourceRequestKey(source) {
  if (!source) return "";
  if (source.kind === "workspace") {
    return `workspace::${workspaceSelectionKeyFor(source.workspace)}`;
  }
  return `${source.addr}::${source.networkId}::${source.nodeId || ""}`;
}
function pageIsVisible() {
  return typeof document === "undefined" || document.visibilityState !== "hidden";
}
function workspaceSnapshotSavedAtMs(source) {
  if (!source || source.kind !== "workspace" || !source.workspace) return 0;
  const raw = Number(source.workspace.last_saved_at_ms || source.workspace.updated_at_ms || 0);
  return Number.isFinite(raw) && raw > 0 ? raw : 0;
}
function workspaceNetworkMeta(workspace, detail = getActiveWorkspaceDetail()) {
  var _ref, _ref2, _workspace$num_hidden, _state$snapshot, _ref3, _ref4, _workspace$desired_aa, _state$snapshot2, _ref5, _workspace$total_neur;
  if (!workspace) return null;
  const status = (detail === null || detail === void 0 ? void 0 : detail.status) || {};
  const hiddenLayers = Number((_ref = (_ref2 = (_workspace$num_hidden = workspace.num_hidden_layers) !== null && _workspace$num_hidden !== void 0 ? _workspace$num_hidden : status.num_hidden_layers) !== null && _ref2 !== void 0 ? _ref2 : (_state$snapshot = state.snapshot) === null || _state$snapshot === void 0 || (_state$snapshot = _state$snapshot.net) === null || _state$snapshot === void 0 ? void 0 : _state$snapshot.num_hidden_layers) !== null && _ref !== void 0 ? _ref : 0);
  const desiredDepth = Number((_ref3 = (_ref4 = (_workspace$desired_aa = workspace.desired_aarnn_depth) !== null && _workspace$desired_aa !== void 0 ? _workspace$desired_aa : status.desired_aarnn_depth) !== null && _ref4 !== void 0 ? _ref4 : (_state$snapshot2 = state.snapshot) === null || _state$snapshot2 === void 0 || (_state$snapshot2 = _state$snapshot2.net) === null || _state$snapshot2 === void 0 ? void 0 : _state$snapshot2.aarnn_layer_depth) !== null && _ref3 !== void 0 ? _ref3 : 0);
  return {
    network_id: workspace.network_id || workspace.workspace_id,
    playing: Boolean(workspace.running),
    total_neurons: Number((_ref5 = (_workspace$total_neur = workspace.total_neurons) !== null && _workspace$total_neur !== void 0 ? _workspace$total_neur : status.total_neurons) !== null && _ref5 !== void 0 ? _ref5 : 0),
    num_layers: hiddenLayers + 1,
    desired_aarnn_depth: desiredDepth,
    neuron_model: status.neuron_model || state.lastModel || "aarnn",
    learning_rule: status.learning_rule || state.lastLearning || "aarnn"
  };
}
function workspaceDistributedNodeMeta(workspace, detail = getActiveWorkspaceDetail()) {
  var _ref6, _ref7;
  if (!workspace) {
    return {
      count: 0,
      nodeIds: []
    };
  }
  const summary = detail && detail.summary && typeof detail.summary === "object" ? detail.summary : null;
  const sourceNodeIds = Array.isArray(summary === null || summary === void 0 ? void 0 : summary.distributed_node_ids) ? summary.distributed_node_ids : Array.isArray(workspace === null || workspace === void 0 ? void 0 : workspace.distributed_node_ids) ? workspace.distributed_node_ids : [];
  const dedupedNodeIds = Array.from(new Set(sourceNodeIds.map(value => String(value || "").trim()).filter(Boolean))).sort((a, b) => a.localeCompare(b));
  const reportedCount = Number((_ref6 = (_ref7 = summary === null || summary === void 0 ? void 0 : summary.distributed_node_count) !== null && _ref7 !== void 0 ? _ref7 : workspace === null || workspace === void 0 ? void 0 : workspace.distributed_node_count) !== null && _ref6 !== void 0 ? _ref6 : 0);
  const normalizedCount = Number.isFinite(reportedCount) && reportedCount > 0 ? Math.trunc(reportedCount) : 0;
  if (dedupedNodeIds.length > 0 || normalizedCount > 0) {
    return {
      count: dedupedNodeIds.length > 0 ? dedupedNodeIds.length : normalizedCount,
      nodeIds: dedupedNodeIds
    };
  }
  if (!workspace.running) {
    return {
      count: 0,
      nodeIds: []
    };
  }
  const autoscaler = state.runtime.autoscaler || {};
  // Fall back to autoscaler topology so authenticated mode can still display
  // distributed node state when workspace summaries lag orchestrator metadata.
  const clusterNodes = Number(autoscaler.cluster_nodes || 0);
  const activeRemoteNodes = Number(autoscaler.active_remote_nodes || 0);
  const inferredCount = Number.isFinite(clusterNodes) && clusterNodes > 1 ? Math.trunc(clusterNodes) : Number.isFinite(activeRemoteNodes) && activeRemoteNodes > 0 ? Math.trunc(activeRemoteNodes) + 1 : 0;
  if (inferredCount <= 1) {
    return {
      count: 0,
      nodeIds: []
    };
  }
  const remoteNodeIds = Array.isArray(autoscaler.active_remote_host_ids) ? autoscaler.active_remote_host_ids : [];
  const inferredNodeIds = ["local", ...Array.from(new Set(remoteNodeIds.map(value => String(value || "").trim()).filter(Boolean))).sort((a, b) => a.localeCompare(b))];
  while (inferredNodeIds.length < inferredCount) {
    inferredNodeIds.push(`remote-${inferredNodeIds.length}`);
  }
  return {
    count: inferredCount,
    nodeIds: inferredNodeIds.slice(0, inferredCount)
  };
}
function activeWorkspaceNeuronCount() {
  const workspace = getActiveWorkspaceMeta();
  if (!workspace) {
    return 0;
  }
  const meta = workspaceNetworkMeta(workspace, getActiveWorkspaceDetail());
  return Math.max(0, Number((meta === null || meta === void 0 ? void 0 : meta.total_neurons) || 0));
}
function runningWorkspaceNeuronCount() {
  return state.runtime.workspaces.reduce((total, workspace) => total + (workspace.running ? Math.max(0, Number(workspace.total_neurons || 0)) : 0), 0);
}
function syncTokenUi() {
  const rate = Math.max(0, Number(state.token.neuronDailyRate || 0));
  const activeBurn = activeWorkspaceNeuronCount() * rate;
  const fleetBurn = runningWorkspaceNeuronCount() * rate;
  if (tokenBalanceEl) {
    if (state.token.loading && state.token.balance === null) {
      tokenBalanceEl.textContent = "Loading...";
    } else if (state.authMode === "none") {
      tokenBalanceEl.textContent = "Sign in required";
    } else {
      tokenBalanceEl.textContent = state.token.balance === null ? "-" : formatTokenAmount(state.token.balance);
    }
  }
  if (tokenBurnRateEl) {
    tokenBurnRateEl.textContent = formatTokenBurn(activeBurn);
  }
  if (tokenFleetBurnRateEl) {
    tokenFleetBurnRateEl.textContent = formatTokenBurn(fleetBurn);
  }
  if (tokenRateModelEl) {
    tokenRateModelEl.textContent = `${formatTokenAmount(rate, "")} / neuron / day`;
  }
  if (tokenStatusNoteEl) {
    let tokenStatusText = "";
    if (state.authMode === "none") {
      tokenStatusText = "Token accounting and checkout links are available after shared commercial sign-in.";
    } else if (!state.user) {
      tokenStatusText = "Sign in to load your shared token balance.";
    } else if (state.token.error) {
      tokenStatusText = state.token.error;
    } else if (state.token.loading && state.token.balance === null) {
      tokenStatusText = "Loading shared token balance...";
    } else {
      const updatedAt = formatTokenTimestamp(state.token.updatedAt);
      tokenStatusText = updatedAt ? `Last updated ${updatedAt}.` : "Projected burn uses the active workspace and running fleet neuron totals.";
    }
    setStablePanelLine(tokenStatusNoteEl, tokenStatusText);
  }
  setLinkVisibility(tokenVaultLink, state.token.tokenVaultUrl || state.commerce.tokenVaultUrl);
  setLinkVisibility(tokenBuyLink, state.token.buyTokensUrl || state.commerce.buyTokensUrl);
  setLinkVisibility(tokenBillingLink, hasBillingUseAccess() ? state.token.billingDashboardUrl || state.commerce.billingDashboardUrl : "");
  setLinkVisibility(tokenAdminLink, hasBillingControlAccess() ? state.token.billingAdminUrl || state.commerce.billingAdminUrl : "");
}
async function loadTokenBalance() {
  if (state.authMode === "none" || !state.user || !hasAarnnRequestAccess()) {
    resetTokenState();
    syncTokenUi();
    return;
  }
  state.token.loading = true;
  state.token.error = "";
  syncTokenUi();
  try {
    const resp = await fetch("/api/tokens");
    if (!resp.ok) {
      state.token.error = "Unable to load token balance right now.";
      return;
    }
    const data = await resp.json();
    const balance = typeof data.balance !== "undefined" ? Number(data.balance) : Number(data.tokens);
    state.token.configured = Boolean(data.configured);
    state.token.balance = Number.isFinite(balance) ? balance : null;
    state.token.updatedAt = typeof data.updated_at === "string" ? data.updated_at : null;
    const rate = Number(data.neuron_daily_rate);
    if (Number.isFinite(rate) && rate >= 0) {
      state.token.neuronDailyRate = rate;
    }
    state.token.tokenVaultUrl = normalizeExternalLink(data.token_vault_url) || state.commerce.tokenVaultUrl;
    state.token.buyTokensUrl = normalizeExternalLink(data.buy_tokens_url) || state.commerce.buyTokensUrl;
    state.token.billingDashboardUrl = normalizeExternalLink(data.billing_dashboard_url) || state.commerce.billingDashboardUrl;
    state.token.billingAdminUrl = normalizeExternalLink(data.billing_admin_url) || state.commerce.billingAdminUrl;
  } catch (_) {
    state.token.error = "Unable to load token balance right now.";
  } finally {
    state.token.loading = false;
    syncTokenUi();
  }
}
function refreshWorkspaceSelect() {
  if (!workspaceSelect) return;
  workspaceSelect.innerHTML = "";
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) {
    const restrictedOpt = document.createElement("option");
    restrictedOpt.value = "";
    restrictedOpt.textContent = "Observation access not granted";
    workspaceSelect.appendChild(restrictedOpt);
    state.runtime.activeWorkspace = "";
    saveActiveWorkspace();
    workspaceSelect.value = "";
    syncWorkspaceUi();
    return;
  }
  if (clusterModeAllowed()) {
    const clusterOpt = document.createElement("option");
    clusterOpt.value = "";
    clusterOpt.textContent = "Cluster / orchestrator mode";
    workspaceSelect.appendChild(clusterOpt);
  }
  state.runtime.workspaces.forEach(workspace => {
    const opt = document.createElement("option");
    opt.value = workspaceSelectionKeyFor(workspace);
    opt.textContent = workspaceStatusLabel(workspace);
    workspaceSelect.appendChild(opt);
  });
  const activeWorkspace = getActiveWorkspaceMeta();
  if (activeWorkspace && state.runtime.activeWorkspace !== workspaceSelectionKeyFor(activeWorkspace)) {
    state.runtime.activeWorkspace = workspaceSelectionKeyFor(activeWorkspace);
    saveActiveWorkspace();
  }
  if (state.runtime.activeWorkspace && !activeWorkspace) {
    state.runtime.activeWorkspace = "";
    saveActiveWorkspace();
  }
  workspaceSelect.value = state.runtime.activeWorkspace || "";
  syncWorkspaceUi();
}
function syncWorkspaceUi() {
  var _detail$summary$runni, _detail$summary2, _ref6, _detail$status$sim_ti, _detail$status, _ref7, _detail$status$step, _detail$status2;
  const workspace = getActiveWorkspaceMeta();
  const detail = getActiveWorkspaceDetail();
  const running = workspace ? Boolean((_detail$summary$runni = detail === null || detail === void 0 || (_detail$summary2 = detail.summary) === null || _detail$summary2 === void 0 ? void 0 : _detail$summary2.running) !== null && _detail$summary$runni !== void 0 ? _detail$summary$runni : workspace.running) : false;
  const simTimeMs = Number((_ref6 = (_detail$status$sim_ti = detail === null || detail === void 0 || (_detail$status = detail.status) === null || _detail$status === void 0 ? void 0 : _detail$status.sim_time_ms) !== null && _detail$status$sim_ti !== void 0 ? _detail$status$sim_ti : workspace === null || workspace === void 0 ? void 0 : workspace.sim_time_ms) !== null && _ref6 !== void 0 ? _ref6 : 0);
  const step = Number((_ref7 = (_detail$status$step = detail === null || detail === void 0 || (_detail$status2 = detail.status) === null || _detail$status2 === void 0 ? void 0 : _detail$status2.step) !== null && _detail$status$step !== void 0 ? _detail$status$step : workspace === null || workspace === void 0 ? void 0 : workspace.step) !== null && _ref7 !== void 0 ? _ref7 : 0);
  const canObserveRuntime = hasAarnnObserveAccess();
  if (workspaceModeEl) {
    workspaceModeEl.textContent = workspace || !clusterModeAllowed() ? "workspace" : "cluster";
  }
  if (workspaceUserInput) {
    if (document.activeElement !== workspaceUserInput) {
      workspaceUserInput.value = runtimeUserLabel();
    }
    workspaceUserInput.disabled = state.authMode !== "none";
  }
  if (workspaceStatusEl) {
    workspaceStatusEl.textContent = state.authMode !== "none" && !canObserveRuntime ? "Observation access not granted" : workspace ? `${running ? "running" : "stopped"} | t=${simTimeMs.toFixed(1)} ms | step ${step}` : "inactive";
  }
  if (workspaceAutoscalerEl) {
    const autoscaler = state.runtime.autoscaler || {};
    workspaceAutoscalerEl.textContent = state.authMode !== "none" && !canObserveRuntime ? "restricted" : autoscaler.provider ? `${autoscaler.provider}${Number(autoscaler.active_remote_nodes || 0) > 0 ? ` | remote ${Number(autoscaler.active_remote_nodes || 0)}` : ""}${autoscaler.last_action ? ` | ${autoscaler.last_action}` : ""}` : "local";
  }
  if (input) input.disabled = !clusterModeAllowed();
  if (addButton) addButton.disabled = !clusterModeAllowed();
  if (workspaceSelect) workspaceSelect.disabled = state.authMode !== "none" && !canObserveRuntime;
  if (workspaceRefreshBtn) workspaceRefreshBtn.disabled = state.authMode !== "none" && !canObserveRuntime;
  if (workspaceCreateBtn) workspaceCreateBtn.disabled = !hasAarnnUseAccess();
  if (workspaceDeleteBtn) workspaceDeleteBtn.disabled = !workspace || !hasAarnnControlAccess();
  if (workspacePullBtn) workspacePullBtn.disabled = !workspace || !canObserveRuntime;
  if (workspacePushBtn) workspacePushBtn.disabled = !workspace || !hasAarnnUseAccess() || !(currentNetworkJson() || currentConfigJson());
  if (workspaceStartBtn) workspaceStartBtn.disabled = !workspace || running || !workspaceActionAllowed("start");
  if (workspaceStopBtn) workspaceStopBtn.disabled = !workspace || !running || !workspaceActionAllowed("stop");
  if (networkSelect) {
    if (!clusterModeAllowed()) {
      networkSelect.disabled = state.runtime.workspaces.length === 0;
    } else {
      networkSelect.disabled = Boolean(workspace);
    }
  }
  if (nodeSelect) {
    if (!clusterModeAllowed()) {
      nodeSelect.disabled = !workspace;
    } else {
      nodeSelect.disabled = Boolean(workspace);
    }
  }
  syncTokenUi();
}
async function loadRuntimeStatus() {
  // Runtime status calls can take longer than the poll interval under load.
  // Serialise requests so a newer poll does not continuously mark all prior
  // responses stale and leave workspace state empty.
  if (runtimeStatusFetchInFlight) {
    runtimeStatusFetchQueued = true;
    return;
  }
  runtimeStatusFetchInFlight = true;
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) {
    clearRestrictedRuntimeState();
    refreshWorkspaceSelect();
    renderWorkspaceSidebar();
    refreshControlButtons();
    runtimeStatusFetchInFlight = false;
    return;
  }
  if (state.authMode !== "none" && !state.user) {
    runtimeStatusFetchInFlight = false;
    return;
  }
  if (!pageIsVisible()) {
    runtimeStatusFetchInFlight = false;
    return;
  }
  const requestSeq = ++runtimeStatusRequestSeq;
  try {
    const resp = await runtimeFetch("/api/runtime/status");
    // Ignore stale responses so an older poll cannot wipe a newer workspace list.
    if (requestSeq !== runtimeStatusRequestSeq) return;
    if (!resp.ok) {
      refreshWorkspaceSelect();
      return;
    }
    const data = await resp.json();
    if (requestSeq !== runtimeStatusRequestSeq) return;
    state.runtime.workspaces = Array.isArray(data.workspaces) ? data.workspaces : [];
    state.runtime.autoscaler = data.autoscaler || null;
    const activeKeys = new Set(state.runtime.workspaces.map(workspace => workspaceSelectionKeyFor(workspace)));
    Array.from(state.runtime.details.keys()).forEach(workspaceKey => {
      if (!activeKeys.has(workspaceKey)) {
        state.runtime.details.delete(workspaceKey);
      }
    });
    const activeWorkspace = getActiveWorkspaceMeta();
    if (activeWorkspace && state.runtime.activeWorkspace !== workspaceSelectionKeyFor(activeWorkspace)) {
      state.runtime.activeWorkspace = workspaceSelectionKeyFor(activeWorkspace);
      saveActiveWorkspace();
    } else if (state.runtime.activeWorkspace && !activeWorkspace) {
      state.runtime.activeWorkspace = "";
      saveActiveWorkspace();
    }
    // Authenticated users with AARNN observation access should open on the
    // configured shared System Neural Network. Keep the cluster view
    // available as an explicit selector option, but do not make an empty
    // cluster view the default when the runtime exposes the shared workspace.
    if (!state.runtime.activeWorkspace && bootstrapDefaultNetwork) {
      const defaultWorkspace = state.runtime.workspaces.find(workspace =>
        (workspace.network_id || workspace.workspace_id) === bootstrapDefaultNetwork
      );
      if (defaultWorkspace) {
        state.runtime.activeWorkspace = workspaceSelectionKeyFor(defaultWorkspace);
        saveActiveWorkspace();
      }
    }
    if (!clusterModeAllowed()) {
      if (!state.runtime.activeWorkspace) {
        var _state$runtime$worksp;
        state.runtime.activeWorkspace = workspaceSelectionKeyFor((_state$runtime$worksp = state.runtime.workspaces[0]) !== null && _state$runtime$worksp !== void 0 ? _state$runtime$worksp : null);
        saveActiveWorkspace();
      }
    }
    if (state.runtime.activeWorkspace) {
      await loadWorkspaceDetail(state.runtime.activeWorkspace);
    }
    refreshWorkspaceSelect();
    if (isWorkspaceMode()) {
      renderWorkspaceSidebar();
      refreshControlButtons();
    }
  } catch (_) {
    if (requestSeq !== runtimeStatusRequestSeq) return;
    refreshWorkspaceSelect();
  } finally {
    runtimeStatusFetchInFlight = false;
    if (runtimeStatusFetchQueued) {
      runtimeStatusFetchQueued = false;
      scheduleMicrotask(() => {
        loadRuntimeStatus();
      });
    }
  }
}
async function createWorkspaceFromCurrentState() {
  var _modelSelector$queryS, _learningSelector$que;
  if (!hasAarnnUseAccess()) {
    setWorkspaceFeedback("AARNN use authorisation is required to create workspaces.", "error");
    setToolStatus("AARNN use authorisation is required to create workspaces.");
    return;
  }
  const name = workspaceNameInput ? workspaceNameInput.value.trim() : "";
  const snapshotJson = currentNetworkJson();
  const configJson = currentConfigJson();
  const activeModel = (_modelSelector$queryS = modelSelector.querySelector("button.active")) === null || _modelSelector$queryS === void 0 ? void 0 : _modelSelector$queryS.dataset.model;
  const activeLearning = (_learningSelector$que = learningSelector.querySelector("button.active")) === null || _learningSelector$que === void 0 ? void 0 : _learningSelector$que.dataset.learning;
  const payload = {
    workspace_id: name ? name.toLowerCase().replace(/[^a-z0-9_.-]+/g, "-") : undefined,
    name: name || undefined,
    snapshot_json: snapshotJson || undefined,
    config_json: snapshotJson ? undefined : configJson || undefined,
    neuron_model: activeModel,
    learning_rule: activeLearning
  };
  try {
    var _detail$summary3;
    const resp = await runtimeFetch("/api/runtime/workspaces", {
      method: "POST",
      headers: {
        "Content-Type": "application/json"
      },
      body: JSON.stringify(payload)
    });
    if (!resp.ok) {
      const err = await resp.json().catch(() => ({}));
      const message = formatWorkspaceApiError(err, "Failed to create workspace.");
      setWorkspaceFeedback(message, "error");
      setToolStatus(message);
      return;
    }
    const detail = await resp.json();
    cacheWorkspaceDetail(detail);
    state.runtime.activeWorkspace = workspaceSelectionKeyFor((detail === null || detail === void 0 ? void 0 : detail.summary) || null) || payload.workspace_id || "";
    saveActiveWorkspace();
    refreshWorkspaceSelect();
    if (workspaceNameInput) workspaceNameInput.value = "";
    await loadRuntimeStatus();
    await loadTokenBalance();
    refreshNetworkSelect();
    await fetchSnapshotForActive();
    await pollActivity();
    const message = `Created workspace ${workspaceBaseLabel((detail === null || detail === void 0 ? void 0 : detail.summary) || null)}.`;
    setWorkspaceFeedback(message, "success");
    setToolStatus(message);
  } catch (_) {
    setWorkspaceFeedback("Failed to create workspace.", "error");
    setToolStatus("Failed to create workspace.");
  }
}
async function deleteSelectedWorkspace() {
  if (!hasAarnnControlAccess()) {
    setWorkspaceFeedback("AARNN control authorisation is required to delete workspaces.", "error");
    setToolStatus("AARNN control authorisation is required to delete workspaces.");
    return;
  }
  const workspace = getActiveWorkspaceMeta();
  if (!workspace) return;
  try {
    const resp = await runtimeFetch(buildWorkspaceApiUrl(workspace), {
      method: "DELETE"
    });
    if (!resp.ok) {
      const err = await resp.json().catch(() => ({}));
      const message = formatWorkspaceApiError(err, "Failed to delete workspace.");
      setWorkspaceFeedback(message, "error");
      setToolStatus(message);
      return;
    }
    state.runtime.details.delete(workspaceSelectionKeyFor(workspace));
    state.runtime.activeWorkspace = "";
    saveActiveWorkspace();
    state.snapshot = null;
    state.activity = null;
    await loadRuntimeStatus();
    refreshNetworkSelect();
    await pollAll();
    if (!isWorkspaceMode()) {
      await fetchSnapshotForActive();
      await pollActivity();
    } else {
      rebuildGraph();
    }
    const message = `Deleted workspace ${workspaceBaseLabel(workspace)}.`;
    setWorkspaceFeedback(message, "success");
    setToolStatus(message);
  } catch (_) {
    setWorkspaceFeedback("Failed to delete workspace.", "error");
    setToolStatus("Failed to delete workspace.");
  }
}
async function importWorkspacePayload(raw, kind, extra = {}) {
  if (!hasAarnnUseAccess()) {
    setWorkspaceFeedback("AARNN use authorisation is required to update workspaces.", "error");
    setToolStatus("AARNN use authorisation is required to update workspaces.");
    return false;
  }
  const workspace = getActiveWorkspaceMeta();
  if (!workspace) {
    setWorkspaceFeedback("Select a workspace first.", "error");
    setToolStatus("Select a workspace first.");
    return false;
  }
  try {
    const resp = await runtimeFetch(buildWorkspaceApiUrl(workspace, "/import"), {
      method: "POST",
      headers: {
        "Content-Type": "application/json"
      },
      body: JSON.stringify({
        payload_json: raw,
        kind,
        replace_baseline: Boolean(extra.replaceBaseline),
        auto_start: Boolean(extra.autoStart),
        neuron_model: extra.neuron_model,
        learning_rule: extra.learning_rule
      })
    });
    if (!resp.ok) {
      const err = await resp.json().catch(() => ({}));
      const message = formatWorkspaceApiError(err, "Failed to update workspace.");
      setWorkspaceFeedback(message, "error");
      setToolStatus(message);
      return false;
    }
    const detail = await resp.json();
    cacheWorkspaceDetail(detail);
    await loadRuntimeStatus();
    await loadTokenBalance();
    await fetchSnapshotForActive();
    await pollActivity();
    setWorkspaceFeedback(`Updated workspace ${workspaceBaseLabel(workspace)}.`, "success");
    return true;
  } catch (_) {
    setWorkspaceFeedback("Failed to update workspace.", "error");
    setToolStatus("Failed to update workspace.");
    return false;
  }
}
async function controlWorkspaceAction(action) {
  if (!workspaceActionAllowed(action)) {
    const level = action === "stop" || action === "reset" || action === "new" ? "control" : "use";
    setWorkspaceFeedback(`AARNN ${level} authorisation is required for workspace action ${action}.`, "error");
    setToolStatus(`AARNN ${level} authorisation is required for workspace action ${action}.`);
    return false;
  }
  const workspace = getActiveWorkspaceMeta();
  if (!workspace) return false;
  try {
    if (action === "start" || action === "stop" || action === "reset") {
      const managed = await submitManagedWorkspaceOperation(workspace, action);
      if (!managed) {
        setWorkspaceFeedback("Secured management operation was not completed.", "error");
        setToolStatus("Secured management operation was not completed.");
        return false;
      }
      await loadRuntimeStatus();
      await loadTokenBalance();
      await fetchSnapshotForActive();
      await pollActivity();
      setWorkspaceFeedback(`Workspace ${workspaceBaseLabel(workspace)} ${action}.`, "success");
      return true;
    }
    const resp = await runtimeFetch(buildWorkspaceApiUrl(workspace, "/control"), {
      method: "POST",
      headers: {
        "Content-Type": "application/json"
      },
      body: JSON.stringify({
        action
      })
    });
    if (!resp.ok) {
      const err = await resp.json().catch(() => ({}));
      const message = formatWorkspaceApiError(err, "Failed to control workspace.");
      setWorkspaceFeedback(message, "error");
      setToolStatus(message);
      return false;
    }
    const detail = await resp.json();
    cacheWorkspaceDetail(detail);
    await loadRuntimeStatus();
    await loadTokenBalance();
    await fetchSnapshotForActive();
    await pollActivity();
    setWorkspaceFeedback(`Workspace ${workspaceBaseLabel(workspace)} ${action}.`, "success");
    return true;
  } catch (_) {
    setWorkspaceFeedback("Failed to control workspace.", "error");
    setToolStatus("Failed to control workspace.");
    return false;
  }
}
function ensureCard(addr) {
  if (state.cards.has(addr)) return state.cards.get(addr);
  const node = targetTemplate.content.firstElementChild.cloneNode(true);
  const btn = node.querySelector(".target-btn");
  const remove = node.querySelector(".target-remove");
  btn.textContent = addr;
  btn.addEventListener("click", () => setActive(addr));
  remove.addEventListener("click", () => removeTarget(addr));
  targetContainer.appendChild(node);
  state.cards.set(addr, {
    node,
    btn
  });
  return state.cards.get(addr);
}
function removeTarget(addr) {
  state.targets = state.targets.filter(t => t !== addr);
  saveTargets();
  const card = state.cards.get(addr);
  if (card) {
    card.node.remove();
    state.cards.delete(addr);
  }
  if (state.active === addr) {
    state.active = state.targets[0] || "";
    saveActive();
  }
}
function addTarget(addr) {
  const normalized = normalizeAddr(addr.trim());
  if (!normalized) return;
  if (state.targets.includes(normalized)) return;
  state.targets.push(normalized);
  saveTargets();
  ensureCard(normalized);
  if (!state.active) {
    setActive(normalized);
  }
}
async function bootstrapDefaultTarget() {
  if (!clusterModeAllowed()) return "";
  try {
    const cfg = await loadBootstrapConfig();
    if (!cfg) return "";
    const defaultAddr = normalizeAddr((cfg.default_orchestrator || "").trim());
    if (!defaultAddr) return "";
    if (!state.targets.includes(defaultAddr)) {
      state.targets.push(defaultAddr);
      saveTargets();
      ensureCard(defaultAddr);
    }
    if (!state.active || !state.targets.includes(state.active)) {
      setActive(defaultAddr);
    }
    if (!routeNetworkOverride && !state.activeNetwork && bootstrapDefaultNetwork) {
      state.activeNetwork = bootstrapDefaultNetwork;
      saveActiveNetwork();
    }
    return defaultAddr;
  } catch (_) {
    return "";
  }
}
addButton.addEventListener("click", () => {
  addTarget(input.value);
  input.value = "";
});
function setActive(addr) {
  state.active = addr;
  saveActive();
  state.snapshotFailures = 0;
  hideGraphContextMenu();
  resetInstrumentationBuffers();
  // Node IDs are ephemeral in clustered runs; default to Auto when switching target.
  state.activeNodeId = "";
  saveActiveNode();
  state.cards.forEach((card, key) => {
    if (key === addr) {
      card.btn.classList.add("active");
    } else {
      card.btn.classList.remove("active");
    }
  });
  syncSimulatorLink();
  refreshNetworkSelect();
}
function refreshNetworkSelect() {
  if (!clusterModeAllowed()) {
    networkSelect.innerHTML = "";
    if (!state.runtime.workspaces.length) {
      const opt = document.createElement("option");
      opt.value = "";
      opt.textContent = hasAarnnObserveAccess() ? "(no workspaces)" : "(observation access not granted)";
      networkSelect.appendChild(opt);
      state.activeNetwork = "";
      saveActiveNetwork();
      refreshNodeSelect();
      refreshControlButtons();
      syncWorkspaceUi();
      return;
    }
    let workspace = getActiveWorkspaceMeta();
    if (!workspace) {
      // In authenticated mode there may be no active key yet; default to the
      // first workspace so NETWORK/NODE controls remain interactive.
      workspace = state.runtime.workspaces[0];
      state.runtime.activeWorkspace = workspaceSelectionKeyFor(workspace);
      saveActiveWorkspace();
    }
    state.runtime.workspaces.forEach(item => {
      const opt = document.createElement("option");
      opt.value = workspaceSelectionKeyFor(item);
      opt.textContent = `${workspaceBaseLabel(item)}${item.running ? " (running)" : ""}`;
      networkSelect.appendChild(opt);
    });
    networkSelect.value = state.runtime.activeWorkspace;
    state.activeNetwork = (workspace === null || workspace === void 0 ? void 0 : workspace.network_id) || (workspace === null || workspace === void 0 ? void 0 : workspace.workspace_id) || "";
    saveActiveNetwork();
    refreshNodeSelect();
    refreshControlButtons();
    syncWorkspaceUi();
    return;
  }
  const workspace = getActiveWorkspaceMeta();
  if (workspace) {
    const networkId = workspace.network_id || workspace.workspace_id;
    networkSelect.innerHTML = "";
    const opt = document.createElement("option");
    opt.value = networkId;
    opt.textContent = `${workspaceBaseLabel(workspace)} (workspace)`;
    networkSelect.appendChild(opt);
    state.activeNetwork = networkId;
    saveActiveNetwork();
    refreshNodeSelect();
    if (state.activeNetwork && state.activeNetwork !== state.lastNetworkId) {
      state.lastNetworkId = state.activeNetwork;
      setLayoutForActiveNetwork();
    }
    refreshControlButtons();
    syncWorkspaceUi();
    return;
  }
  const networks = state.networksByTarget.get(state.active) || [];
  const current = state.activeNetwork;
  networkSelect.innerHTML = "";
  if (networks.length === 0) {
    const fallbackNetwork = state.activeNetwork || bootstrapDefaultNetwork;
    if (fallbackNetwork) {
      const opt = document.createElement("option");
      opt.value = fallbackNetwork;
      opt.textContent = `${fallbackNetwork} (starting)`;
      networkSelect.appendChild(opt);
      state.activeNetwork = fallbackNetwork;
      networkSelect.value = fallbackNetwork;
      syncSimulatorLink();
      refreshNodeSelect();
      refreshControlButtons();
      return;
    }
    const opt = document.createElement("option");
    opt.value = "";
    opt.textContent = "(no networks)";
    networkSelect.appendChild(opt);
    state.activeNetwork = "";
    saveActiveNetwork();
    state.graph = null;
    resetInstrumentationBuffers();
    drawNetwork();
    refreshControlButtons();
    return;
  }
  networks.forEach(n => {
    const opt = document.createElement("option");
    opt.value = n.network_id;
    opt.textContent = n.network_id;
    networkSelect.appendChild(opt);
  });
  if (!networks.some(n => n.network_id === current)) {
    const preferred = routeNetworkOverride || bootstrapDefaultNetwork;
    state.activeNetwork = networks.some(n => n.network_id === preferred) ? preferred : networks[0].network_id;
    saveActiveNetwork();
    state.activeNodeId = "";
    saveActiveNode();
  }
  networkSelect.value = state.activeNetwork;
  syncSimulatorLink();
  refreshNodeSelect();
  if (state.activeNetwork && state.activeNetwork !== state.lastNetworkId) {
    state.lastNetworkId = state.activeNetwork;
    setLayoutForActiveNetwork();
  }
  fetchSnapshotForActive();
  refreshControlButtons();
}
networkSelect.addEventListener("change", () => {
  if (!clusterModeAllowed()) {
    const selectedWorkspace = networkSelect.value || "";
    if (workspaceSelect && workspaceSelect.value !== selectedWorkspace) {
      workspaceSelect.value = selectedWorkspace;
      workspaceSelect.dispatchEvent(new Event("change"));
      return;
    }
    state.runtime.activeWorkspace = selectedWorkspace;
    saveActiveWorkspace();
    refreshWorkspaceSelect();
    refreshNetworkSelect();
    fetchSnapshotForActive();
    pollActivity();
    return;
  }
  if (isWorkspaceMode()) {
    refreshNetworkSelect();
    return;
  }
  state.activeNetwork = networkSelect.value;
  saveActiveNetwork();
  state.snapshotFailures = 0;
  hideGraphContextMenu();
  resetInstrumentationBuffers();
  state.activeNodeId = "";
  saveActiveNode();
  syncSimulatorLink();
  refreshNodeSelect();
  if (state.activeNetwork && state.activeNetwork !== state.lastNetworkId) {
    state.lastNetworkId = state.activeNetwork;
    setLayoutForActiveNetwork();
  }
  fetchSnapshotForActive();
  refreshControlButtons();
});
function refreshNodeSelect() {
  if (isWorkspaceMode()) {
    nodeSelect.innerHTML = "";
    const allOpt = document.createElement("option");
    allOpt.value = "";
    allOpt.textContent = "All nodes";
    nodeSelect.appendChild(allOpt);
    const workspace = getActiveWorkspaceMeta();
    const distributionMeta = workspaceDistributedNodeMeta(workspace, getActiveWorkspaceDetail());
    distributionMeta.nodeIds.forEach(nodeId => {
      const opt = document.createElement("option");
      opt.value = nodeId;
      opt.textContent = nodeId === "local" ? "local (controller)" : nodeId;
      nodeSelect.appendChild(opt);
    });
    if (![...nodeSelect.options].some(o => o.value === state.activeNodeId)) {
      state.activeNodeId = "";
      saveActiveNode();
    }
    nodeSelect.value = state.activeNodeId;
    return;
  }
  const status = state.statusByTarget.get(state.active);
  const nodes = status ? status.nodes || [] : [];
  nodeSelect.innerHTML = "";
  const autoOpt = document.createElement("option");
  autoOpt.value = "";
  autoOpt.textContent = "Auto";
  nodeSelect.appendChild(autoOpt);
  if (state.activeNetwork) {
    nodes.filter(n => (n.active_networks || []).includes(state.activeNetwork)).forEach(n => {
      const opt = document.createElement("option");
      opt.value = n.node_id;
      opt.textContent = n.node_id;
      nodeSelect.appendChild(opt);
    });
  }
  if (![...nodeSelect.options].some(o => o.value === state.activeNodeId)) {
    state.activeNodeId = "";
    saveActiveNode();
  }
  nodeSelect.value = state.activeNodeId;
}
nodeSelect.addEventListener("change", () => {
  state.activeNodeId = nodeSelect.value;
  saveActiveNode();
  syncSimulatorLink();
  if (isWorkspaceMode()) {
    renderWorkspaceSidebar();
    return;
  }
  hideGraphContextMenu();
  resetInstrumentationBuffers();
  fetchSnapshotForActive();
});
function renderSidebar(nodes, networks, aggregate = null) {
  const formatGaPacing = node => node && node.ga_pacing ? `Yes${node.ga_pacing_reason ? ` (${node.ga_pacing_reason})` : ""}` : "No";
  const formatGaRamp = node => {
    if (!node || !node.ga_ramp_active) return "No";
    const pop = Math.max(1, Number(node.ga_ramp_population || 0));
    const workers = Math.max(1, Number(node.ga_ramp_worker_cap || 0));
    const simMs = Number(node.ga_ramp_sim_time_ms || 0);
    return `pop ${pop} | workers ${workers} | sim ${simMs.toFixed(0)} ms`;
  };
  const formatComm = node => {
    if (!node || typeof node !== "object") return "unknown";
    const summary = node.comm_protocol || "unknown";
    const peers = node.peer_comm_protocols && typeof node.peer_comm_protocols === "object" ? Object.entries(node.peer_comm_protocols).map(([peer, proto]) => `${peer}:${proto}`).sort() : [];
    return peers.length ? `${summary} [${peers.join(", ")}]` : summary;
  };
  const dashboardNodes = (aggregate === null || aggregate === void 0 ? void 0 : aggregate.nodes) || nodes;
  const dashboardNetworks = (aggregate === null || aggregate === void 0 ? void 0 : aggregate.networks) || networks;
  const primary = nodes.find(n => state.activeNodeId && n.node_id === state.activeNodeId) || [...nodes].sort((a, b) => Number(b.capacity_score || 0) - Number(a.capacity_score || 0))[0] || null;
  if (!primary) {
    cpuEl.textContent = "0.0%";
    ramEl.textContent = "0 MB";
    tempEl.textContent = "n/a";
    gpuEl.textContent = "Not detected";
    gpuStatusEl.textContent = "Inactive";
    neuronsEl.textContent = "0";
    depthStatusEl.textContent = "0/0";
    capacityScoreEl.textContent = "0.00";
    gaRunningEl.textContent = "No";
    gaPacingEl.textContent = "No";
    gaRampEl.textContent = "No";
    gaProgressEl.textContent = "-";
    gaBestEl.textContent = "-";
    stepTimeEl.textContent = "0.00 ms";
  } else {
    const ramTotal = formatBytes(primary.total_ram);
    const ramAvail = formatBytes(primary.available_ram);
    const gpuCount = Number(primary.num_gpus || 0);
    const hostNeuronCount = Number(primary.num_neurons || 0);
    const hostRedundant = Number(primary.redundant_neurons || 0);
    const selectedNetwork = networks.find(network => network.network_id === state.activeNetwork) || null;
    const selectedTotals = selectedNetwork ? placementNeuronTotals(selectedNetwork.distribution) : null;
    const selectedNeuronCount = selectedTotals && selectedTotals.activeKnown
      ? Number(selectedTotals.active || 0)
      : Number(selectedNetwork && selectedNetwork.total_neurons || 0);
    const selectedRedundant = selectedTotals && selectedTotals.backupKnown
      ? Number(selectedTotals.backup || 0)
      : null;
    const curDepth = Number(primary.current_aarnn_depth || 0);
    const wantDepth = Number(primary.desired_aarnn_depth || 0);
    const stepMs = Number(primary.avg_step_time_ms || 0);
    cpuEl.textContent = `${Number(primary.cpu_usage || 0).toFixed(1)}%`;
    ramEl.textContent = `${ramAvail}/${ramTotal}`;
    tempEl.textContent = Number(primary.temperature_c || 0) > 0 ? `${Number(primary.temperature_c).toFixed(1)} C` : "n/a";
    gpuEl.textContent = gpuCount > 0 ? `${gpuCount} detected (OpenCL)` : "Not detected";
    gpuStatusEl.textContent = gpuCount > 0 ? getActivePlaying() ? "Active" : "Idle" : "Inactive";
    neuronsEl.textContent = selectedNetwork
      ? selectedRedundant === null
        ? `${selectedNeuronCount} (redundant unreported)`
        : `${selectedNeuronCount} (+${selectedRedundant} redundant)`
      : "unreported";
    if (hostNeuronsEl) {
      hostNeuronsEl.textContent = hostRedundant > 0
        ? `${hostNeuronCount} (+${hostRedundant} redundant)`
        : `${hostNeuronCount}`;
    }
    depthStatusEl.textContent = `${curDepth}/${wantDepth}`;
    capacityScoreEl.textContent = Number(primary.capacity_score || 0).toFixed(2);
    gaRunningEl.textContent = primary.ga_running ? "Yes" : "No";
    gaPacingEl.textContent = formatGaPacing(primary);
    gaRampEl.textContent = formatGaRamp(primary);
    gaProgressEl.textContent = primary.ga_evaluating ? `${Math.round((primary.ga_eval_progress || 0) * 100)}%` : primary.ga_running ? `Gen ${primary.ga_generation}` : "-";
    gaBestEl.textContent = typeof primary.ga_best_fitness === "number" ? primary.ga_best_fitness.toFixed(3) : "-";
    stepTimeEl.textContent = `${stepMs.toFixed(2)} ms`;
  }
  activeTargetEl.textContent = state.active || "-";
  nodesCountEl.textContent = dashboardNodes.length.toString();
  networksCountEl.textContent = dashboardNetworks.length.toString();
  const totalClusterEvals = dashboardNodes.reduce((sum, n) => sum + (n.ga_total_evaluations || 0), 0);
  clusterGaEvalsEl.textContent = totalClusterEvals.toString();
  const nodeRows = dashboardNodes.map(n => {
    const ramTotal = formatBytes(n.total_ram);
    const ramAvail = formatBytes(n.available_ram);
    const temp = Number(n.temperature_c || 0) > 0 ? `${Number(n.temperature_c).toFixed(1)} C` : "n/a";
    const pacing = n.ga_pacing ? `Pacing: ${n.ga_pacing_reason || "yes"}` : "Pacing: No";
    const ramp = formatGaRamp(n);
    const evals = n.ga_total_evaluations || 0;
    const share = totalClusterEvals > 0 ? (evals / totalClusterEvals * 100).toFixed(1) : "0.0";
    const depth = `${Number(n.current_aarnn_depth || 0)}/${Number(n.desired_aarnn_depth || 0)}`;
    const neurons = Number(n.num_neurons || 0);
    const capacity = Number(n.capacity_score || 0).toFixed(2);
    const comm = formatComm(n);
    const nodeLabel = n.node_id || n.address || "node";
    let gaStatus = `GA Evals: ${evals} (${share}%)`;
    if (n.ga_running) {
      const best = typeof n.ga_best_fitness === "number" ? n.ga_best_fitness.toFixed(3) : "-";
      gaStatus += ` | Gen ${n.ga_generation} | Best ${best}`;
    }
    if (ramp !== "No") {
      gaStatus += ` | Ramp ${ramp}`;
    }
    if (n.ga_evaluating) {
      gaStatus += ` | EVALUATING${n.ga_active_eval_seed > 0 ? ` (seed ${n.ga_active_eval_seed})` : ""}`;
    }
    return `<div class="line">${escapeHtml(`${nodeLabel} | CPU ${Number(n.cpu_usage || 0).toFixed(1)}% | RAM ${ramAvail}/${ramTotal} | Temp ${temp} | Neurons ${neurons} | Depth ${depth} | Cap ${capacity} | Comm ${comm} | ${pacing}`)}<br/><small>${escapeHtml(gaStatus)}</small></div>`;
  }).join("");
  const networkRows = dashboardNetworks.map(n => {
    const stateLabel = n.playing ? "running" : "stopped";
    const distribution = Array.isArray(n.distribution) ? n.distribution : [];
    const distText = distribution.map(d => {
      const counts = Object.entries(d.layer_neuron_counts || {}).sort((a, b) => Number(a[0]) - Number(b[0])).map(([layer, count]) => `${layer}(${count})`).join(", ");
      return `${d.node_id}: [${counts}]`;
    }).join(" | ");
    return `<div class="line">${escapeHtml(`${n.network_id} | ${stateLabel} | dt ${Number(n.current_dt || 0).toFixed(3)} ms | neurons ${Number(n.total_neurons || 0)} | layers ${Number(n.num_layers || 0)}`)}${distText ? `<br/><small>${escapeHtml(distText)}</small>` : ""}</div>`;
  }).join("");
  setStableSublist(clusterNodesEl, nodeRows);
  setStableSublist(clusterNetworksEl, networkRows);
}
function renderWorkspaceSidebar() {
  var _detail$summary$runni2, _detail$summary4, _ref8, _detail$status$sim_ti2, _detail$status3, _ref9, _detail$status$step2, _detail$status4, _ref0, _detail$status$total_, _detail$status5, _ref1, _ref10, _detail$status$num_hi, _detail$status6, _state$snapshot3, _ref11, _ref12, _detail$status$desire, _detail$status7, _state$snapshot4;
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) {
    setPlaceholder();
    activeTargetEl.textContent = "workspace access pending";
    clusterNodesEl.innerHTML = "<div class=\"line\">AARNN observation authorisation is not granted for this session.</div>";
    clusterNetworksEl.innerHTML = "<div class=\"line\">Request observation or use access to view workspace runtime detail.</div>";
    return;
  }
  const workspace = getActiveWorkspaceMeta();
  const detail = getActiveWorkspaceDetail();
  if (!workspace) {
    setPlaceholder();
    return;
  }
  const status = (detail === null || detail === void 0 ? void 0 : detail.status) || {};
  const running = Boolean((_detail$summary$runni2 = detail === null || detail === void 0 || (_detail$summary4 = detail.summary) === null || _detail$summary4 === void 0 ? void 0 : _detail$summary4.running) !== null && _detail$summary$runni2 !== void 0 ? _detail$summary$runni2 : workspace.running);
  const simTimeMs = Number((_ref8 = (_detail$status$sim_ti2 = detail === null || detail === void 0 || (_detail$status3 = detail.status) === null || _detail$status3 === void 0 ? void 0 : _detail$status3.sim_time_ms) !== null && _detail$status$sim_ti2 !== void 0 ? _detail$status$sim_ti2 : workspace.sim_time_ms) !== null && _ref8 !== void 0 ? _ref8 : 0);
  const step = Number((_ref9 = (_detail$status$step2 = detail === null || detail === void 0 || (_detail$status4 = detail.status) === null || _detail$status4 === void 0 ? void 0 : _detail$status4.step) !== null && _detail$status$step2 !== void 0 ? _detail$status$step2 : workspace.step) !== null && _ref9 !== void 0 ? _ref9 : 0);
  const totalNeurons = Number((_ref0 = (_detail$status$total_ = detail === null || detail === void 0 || (_detail$status5 = detail.status) === null || _detail$status5 === void 0 ? void 0 : _detail$status5.total_neurons) !== null && _detail$status$total_ !== void 0 ? _detail$status$total_ : workspace.total_neurons) !== null && _ref0 !== void 0 ? _ref0 : 0);
  const hiddenLayers = Number((_ref1 = (_ref10 = (_detail$status$num_hi = detail === null || detail === void 0 || (_detail$status6 = detail.status) === null || _detail$status6 === void 0 ? void 0 : _detail$status6.num_hidden_layers) !== null && _detail$status$num_hi !== void 0 ? _detail$status$num_hi : workspace.num_hidden_layers) !== null && _ref10 !== void 0 ? _ref10 : (_state$snapshot3 = state.snapshot) === null || _state$snapshot3 === void 0 || (_state$snapshot3 = _state$snapshot3.net) === null || _state$snapshot3 === void 0 ? void 0 : _state$snapshot3.num_hidden_layers) !== null && _ref1 !== void 0 ? _ref1 : 0);
  const totalLayers = Math.max(0, hiddenLayers + 1);
  const depth = Number((_ref11 = (_ref12 = (_detail$status$desire = detail === null || detail === void 0 || (_detail$status7 = detail.status) === null || _detail$status7 === void 0 ? void 0 : _detail$status7.desired_aarnn_depth) !== null && _detail$status$desire !== void 0 ? _detail$status$desire : workspace.desired_aarnn_depth) !== null && _ref12 !== void 0 ? _ref12 : (_state$snapshot4 = state.snapshot) === null || _state$snapshot4 === void 0 || (_state$snapshot4 = _state$snapshot4.net) === null || _state$snapshot4 === void 0 ? void 0 : _state$snapshot4.aarnn_layer_depth) !== null && _ref11 !== void 0 ? _ref11 : 0);
  const distributionMeta = workspaceDistributedNodeMeta(workspace, detail);
  const distributedNodeCount = Math.max(0, Number(distributionMeta.count || 0));
  const distributionLabel = distributionMeta.nodeIds.length ? distributionMeta.nodeIds.join(", ") : distributedNodeCount > 0 ? `${distributedNodeCount} nodes` : "none reported";
  const selectedNodeLabel = state.activeNodeId ? ` | selected ${state.activeNodeId}` : "";
  const updatedAtText = Number(workspace.updated_at_ms || 0) > 0 ? new Date(Number(workspace.updated_at_ms)).toLocaleString() : "n/a";
  cpuEl.textContent = "n/a";
  ramEl.textContent = "sandbox";
  tempEl.textContent = "n/a";
  gpuEl.textContent = "Engine-managed";
  gpuStatusEl.textContent = running ? "Active" : "Idle";
  neuronsEl.textContent = `${totalNeurons}`;
  if (hostNeuronsEl) hostNeuronsEl.textContent = `${totalNeurons} (sandbox)`;
  depthStatusEl.textContent = depth > 0 ? `${depth}/${depth}` : "0/0";
  capacityScoreEl.textContent = "n/a";
  gaRunningEl.textContent = "No";
  gaPacingEl.textContent = "No";
  gaRampEl.textContent = "No";
  gaProgressEl.textContent = "-";
  gaBestEl.textContent = "-";
  clusterGaEvalsEl.textContent = "0";
  stepTimeEl.textContent = running ? "engine" : "-";
  activeTargetEl.textContent = `workspace:${workspaceBaseLabel(workspace)}`;
  nodesCountEl.textContent = distributedNodeCount.toString();
  networksCountEl.textContent = "1";
  clusterNodesEl.innerHTML = `<div class="line">${escapeHtml(`sandbox | owner ${workspaceOwnerId(workspace)} | ${running ? "running" : "stopped"} | step ${step} | distributed nodes ${distributedNodeCount} | ${distributionLabel}${selectedNodeLabel} | updated ${updatedAtText}`)}</div>`;
  clusterNetworksEl.innerHTML = `<div class="line">${escapeHtml(`${workspaceBaseLabel(workspace)} | ${running ? "running" : "stopped"} | t ${simTimeMs.toFixed(1)} ms | neurons ${totalNeurons} | layers ${totalLayers} | model ${status.neuron_model || state.lastModel || "aarnn"} | learning ${status.learning_rule || state.lastLearning || "aarnn"}`)}</div>`;
}
function getActiveNetworkMeta() {
  if (isWorkspaceMode()) {
    return workspaceNetworkMeta(getActiveWorkspaceMeta());
  }
  const networks = state.networksByTarget.get(state.active) || [];
  return networks.find(n => n.network_id === state.activeNetwork);
}
function getActiveOrchestratorAddr() {
  if (isWorkspaceMode()) return "";
  const status = state.statusByTarget.get(state.active);
  return normalizeAddr((status === null || status === void 0 ? void 0 : status.orchestrator) || state.active || "");
}
function playingKey(addr, networkId) {
  if (!addr || !networkId) return "";
  return `${addr}::${networkId}`;
}
function getActivePlaying() {
  if (isWorkspaceMode()) {
    var _getActiveWorkspaceMe;
    return Boolean((_getActiveWorkspaceMe = getActiveWorkspaceMeta()) === null || _getActiveWorkspaceMe === void 0 ? void 0 : _getActiveWorkspaceMe.running);
  }
  const key = playingKey(state.active, state.activeNetwork);
  if (key && state.playingOverride.has(key)) {
    return Boolean(state.playingOverride.get(key));
  }
  const meta = getActiveNetworkMeta();
  return Boolean(meta && meta.playing);
}
function setActiveNetworkPlaying(playing) {
  if (isWorkspaceMode()) {
    const workspace = getActiveWorkspaceMeta();
    const detail = getActiveWorkspaceDetail();
    if (workspace) {
      workspace.running = playing;
    }
    if (detail !== null && detail !== void 0 && detail.summary) {
      detail.summary.running = playing;
    }
    refreshControlButtons();
    syncWorkspaceUi();
    return;
  }
  const networks = state.networksByTarget.get(state.active);
  if (networks) {
    const meta = networks.find(n => n.network_id === state.activeNetwork);
    if (meta) {
      meta.playing = playing;
    }
  }
  const key = playingKey(state.active, state.activeNetwork);
  if (key) {
    state.playingOverride.set(key, playing);
  }
  refreshControlButtons();
}
function refreshControlNote() {
  if (!controlNoteEl) return;
  let noteText = "";
  if (isWorkspaceMode()) {
    if (state.authMode !== "none" && !hasAarnnObserveAccess()) {
      noteText = "AARNN observation authorisation is not granted for this session.";
      setStablePanelLine(controlNoteEl, noteText);
      return;
    }
    const workspace = getActiveWorkspaceMeta();
    if (!workspace) {
      noteText = "Select a workspace or switch to cluster mode to control a runtime.";
      setStablePanelLine(controlNoteEl, noteText);
      return;
    }
    if (getActivePlaying() && !workspaceActionAllowed("stop")) {
      noteText = `Workspace ${workspaceBaseLabel(workspace)} is running. AARNN control authorisation is required to stop, reset, or replace it.`;
      setStablePanelLine(controlNoteEl, noteText);
      return;
    }
    if (!getActivePlaying() && !workspaceActionAllowed("start")) {
      noteText = `Workspace ${workspaceBaseLabel(workspace)} is available. AARNN use authorisation is required to start or update it.`;
      setStablePanelLine(controlNoteEl, noteText);
      return;
    }
    noteText = `Controls go to workspace runtime ${workspaceBaseLabel(workspace)}.`;
    setStablePanelLine(controlNoteEl, noteText);
    return;
  }
  const orchestrator = getActiveOrchestratorAddr();
  if (!orchestrator || !state.activeNetwork) {
    noteText = "Select an orchestrator and cluster network to control.";
    setStablePanelLine(controlNoteEl, noteText);
    return;
  }
  if (state.activeNodeId) {
    noteText = `Controls go through orchestrator ${orchestrator} for cluster network ${state.activeNetwork}. Node focus ${state.activeNodeId} only changes the snapshot and activity source.`;
    setStablePanelLine(controlNoteEl, noteText);
    return;
  }
  noteText = `Controls go through orchestrator ${orchestrator} for cluster network ${state.activeNetwork}. Node focus only changes the snapshot and activity source.`;
  setStablePanelLine(controlNoteEl, noteText);
}
function refreshControlButtons() {
  if (!startStopBtn || !repeatBtn || !resetBtn || !newBtn) return;
  if (isWorkspaceMode()) {
    const workspace = getActiveWorkspaceMeta();
    const playing = getActivePlaying();
    startStopBtn.textContent = playing ? "Stop" : "Start";
    startStopBtn.disabled = !workspace || !workspaceActionAllowed(playing ? "stop" : "start");
    repeatBtn.disabled = !workspace || !workspaceActionAllowed("repeat");
    resetBtn.disabled = !workspace || !workspaceActionAllowed("reset");
    newBtn.disabled = !workspace || !workspaceActionAllowed("new");
    startStopBtn.title = "Start or stop the active workspace runtime";
    repeatBtn.title = "Reset the workspace state and start from t=0";
    resetBtn.title = "Reset the workspace to its startup state and keep it stopped";
    newBtn.title = "Replace the workspace with a fresh single-neuron network";
    refreshControlNote();
    syncWorkspaceUi();
    return;
  }
  const canControl = Boolean(state.active && state.activeNetwork);
  const playing = getActivePlaying();
  startStopBtn.textContent = playing ? "Stop" : "Start";
  startStopBtn.disabled = !canControl;
  repeatBtn.disabled = !canControl;
  resetBtn.disabled = !canControl;
  newBtn.disabled = !canControl;
  startStopBtn.title = "Start or stop the selected cluster network through its orchestrator";
  repeatBtn.title = "Reset the selected cluster network and start it from t=0 through its orchestrator";
  resetBtn.title = "Reset the selected cluster network to its startup state and keep it stopped";
  newBtn.title = "Replace the selected cluster network with a fresh single-neuron network";
  refreshControlNote();
}
function setLayout(layout, {
  save = true,
  resetView = true
} = {}) {
  const requestedLayout = layout === "conventional" ? "conventional" : "aarnn";
  const currentStage = Number(state.render.visualizationStage) || 5;
  const stage = requestedLayout === "conventional"
    ? Math.min(3, currentStage)
    : Math.max(4, currentStage);
  state.render.visualizationStage = stage;
  state.render.visualizationAuto = false;
  const previousLayout = state.render.layout;
  state.render.layout = requestedLayout;
  if (resetView && state.render.layout === "conventional") {
    state.view.rotation = 0;
  }
  if (save) {
    saveRenderSettings();
  }
  updateLayoutButtons();
  syncVisualizationControls();
  updateNetworkViewLayout();
  rebuildGraph();
  if (previousLayout !== state.render.layout) refreshSnapshotForView();
}
function setLayoutForActiveNetwork() {
  // Network model metadata must not override a user's complexity preference.
  syncVisualizationControls();
}
function updateLayoutButtons() {
  layoutButtons.forEach(btn => {
    btn.classList.toggle("active", btn.dataset.layout === state.render.layout);
  });
}
function updateNetworkViewLayout() {
  if (!networkView) return;
  networkView.classList.toggle("conventional", state.render.layout === "conventional");
  networkView.dataset.displayMode = state.render.layout === "conventional" ? "synthetic_columns" : "anatomical";
  const viewKey = state.render.layout === "conventional" ? "synthetic_columns" : "anatomical";
  const contract = state.snapshot && state.snapshot.display_snapshots ? state.snapshot.display_snapshots[viewKey] : null;
  networkView.dataset.displayProvenance = contract && contract.provenance ? String(contract.provenance) : "legacy_fallback";
  networkView.dataset.displayCompleteness = contract && contract.coverage ? String(Boolean(contract.coverage.complete)) : "false";
  networkView.dataset.visualizationStage = String(resolvedVisualizationStage());
  networkView.title = contract && contract.coverage && contract.coverage.unavailable_reason ? `Anatomical data unavailable: ${contract.coverage.unavailable_reason}` : contract && contract.provenance ? `Display provenance: ${contract.provenance}` : "Legacy display fallback";
}

function visualizationSnapshots() {
  const views = state.snapshot && state.snapshot.display_snapshots;
  return views && typeof views === "object" ? views : {};
}

function maximumVisualizationStage() {
  const views = visualizationSnapshots();
  return visualizationPolicy
    ? visualizationPolicy.highestSupported(views.synthetic_columns, views.anatomical)
    : 6;
}

function resolvedVisualizationStage() {
  return Math.min(9, Number(state.render.visualizationStage) || 5, maximumVisualizationStage());
}

function syncVisualizationControls() {
  const stage = Math.max(1, Math.min(9, Number(state.render.visualizationStage) || 5));
  const resolved = resolvedVisualizationStage();
  if (visualizationStageInput) visualizationStageInput.value = String(stage);
  if (visualizationAutoInput) visualizationAutoInput.checked = Boolean(state.render.visualizationAuto);
  if (visualizationStageLabel) {
    const name = visualizationPolicy && visualizationPolicy.labels[resolved - 1];
    const mode = state.render.visualizationAuto ? "Auto" : "Manual";
    visualizationStageLabel.textContent = `${mode} · stage ${resolved} · ${name || "visual detail"}${resolved < stage ? ` · geometry available through stage ${maximumVisualizationStage()}` : ""}`;
  }
}

function syncFpvVisualizationControl() {
  if (!fpvStageInput || !fpvStageLabel) return;
  const requested = Math.max(1, Math.min(9, Number(fpvStageInput.value) || 5));
  const scene = fpvScene();
  const available = scene
    ? visualizationPolicy.highestSupported(null, scene)
    : 6;
  const target = fpvStageAutoInput && fpvStageAutoInput.checked
    ? visualizationPolicy.update(requested, Number(fpvZoom && fpvZoom.value) || 1,
      state.visualization.latencyMs, available, performance.now() - state.visualization.lastStageChangeAt)
    : Math.min(requested, available);
  const name = visualizationPolicy && visualizationPolicy.labels[target - 1];
  fpvStageLabel.textContent = `${fpvStageAutoInput && fpvStageAutoInput.checked ? "Auto" : "Manual"} · stage ${target} · ${name || "Visual detail"}${target < requested ? ` · available through ${available}` : ""}`;
}

function syncFpvWaypointControls() {
  if (fpvWaypointSelect) {
    const previous = Number(fpvWaypointSelect.value);
    fpvWaypointSelect.replaceChildren();
    state.fpv.waypoints.forEach((identity, index) => {
      const option = document.createElement("option");
      option.value = String(index);
      option.textContent = `Waypoint ${index + 1} · ${identity.split(":")[0]}`;
      fpvWaypointSelect.append(option);
    });
    const selected = state.fpv.selectedWaypointIndex >= 0
      ? state.fpv.selectedWaypointIndex
      : previous;
    state.fpv.selectedWaypointIndex = state.fpv.waypoints.length
      ? Math.max(0, Math.min(state.fpv.waypoints.length - 1, selected))
      : -1;
    if (state.fpv.selectedWaypointIndex >= 0) fpvWaypointSelect.value = String(state.fpv.selectedWaypointIndex);
  }
  const index = state.fpv.selectedWaypointIndex;
  const setting = index >= 0 ? state.fpv.waypointStages[index] : null;
  if (setting) {
    if (fpvStageInput) fpvStageInput.value = String(setting.stage);
    if (fpvStageAutoInput) fpvStageAutoInput.checked = setting.automatic;
    if (fpvZoom) fpvZoom.value = String(setting.zoom);
  }
  syncFpvVisualizationControl();
}

function updateSelectedFpvWaypoint(patch) {
  const index = state.fpv.selectedWaypointIndex;
  if (index < 0 || index >= state.fpv.waypointStages.length) return;
  state.fpv.waypointStages[index] = {
    ...state.fpv.waypointStages[index],
    ...patch
  };
  syncFpvWaypointControls();
  drawFpvMap();
}

function applyVisualizationStage(stage, { automatic = false, save = true, redraw = true } = {}) {
  const requested = Math.max(1, Math.min(9, Math.trunc(Number(stage) || 1)));
  const previousLayout = state.render.layout;
  state.render.visualizationStage = requested;
  state.render.visualizationAuto = Boolean(automatic);
  state.render.layout = requested <= 3 ? "conventional" : "aarnn";
  if (previousLayout !== state.render.layout && state.render.layout === "conventional") state.view.rotation = 0;
  state.visualization.lastStageChangeAt = performance.now();
  if (save) saveRenderSettings();
  syncVisualizationControls();
  updateLayoutButtons();
  updateNetworkViewLayout();
  if (redraw) rebuildGraph();
}
async function pollTarget(addr) {
  try {
    const res = await fetch(`/api/status?addr=${encodeURIComponent(addr)}`);
    if (!res.ok) {
      return null;
    }
    return await res.json();
  } catch (_) {
    return null;
  }
}
async function pollAll() {
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) {
    return;
  }
  if (state.authMode !== "none" && !state.user) {
    return;
  }
  if (!pageIsVisible()) {
    return;
  }
  if (isWorkspaceMode()) {
    renderWorkspaceSidebar();
    refreshNetworkSelect();
    renderPlacement();
    return;
  }
  if (!state.targets.length) {
    state.statusByTarget.clear();
    state.networksByTarget.clear();
    state.active = "";
    renderSidebar([], [], {
      nodes: [],
      networks: []
    });
    refreshNetworkSelect();
    return;
  }
  const results = await Promise.all(state.targets.map(addr => pollTarget(addr)));
  results.forEach((result, idx) => {
    const addr = state.targets[idx];
    if (!result) {
      state.networksByTarget.delete(addr);
      state.statusByTarget.delete(addr);
      return;
    }
    const networks = result.networks || [];
    state.networksByTarget.set(addr, networks);
    networks.forEach(n => {
      const key = playingKey(addr, n.network_id);
      if (key && state.playingOverride.has(key)) {
        if (state.playingOverride.get(key) === Boolean(n.playing)) {
          state.playingOverride.delete(key);
        }
      }
    });
    state.statusByTarget.set(addr, result);
  });
  if (!state.active || !state.targets.includes(state.active)) {
    setActive(state.targets[0]);
  }
  if (statusHealthScore(state.statusByTarget.get(state.active)) === 0) {
    let bestTarget = "";
    let bestScore = 0;
    state.targets.forEach(addr => {
      const score = statusHealthScore(state.statusByTarget.get(addr));
      if (score > bestScore) {
        bestScore = score;
        bestTarget = addr;
      }
    });
    if (bestTarget && bestTarget !== state.active) {
      setActive(bestTarget);
    }
  }
  const activeStatus = state.statusByTarget.get(state.active);
  const aggregate = aggregateClusterStatus();
  renderSidebar((activeStatus === null || activeStatus === void 0 ? void 0 : activeStatus.nodes) || [], (activeStatus === null || activeStatus === void 0 ? void 0 : activeStatus.networks) || [], aggregate);
  refreshNetworkSelect();
  renderPlacement();
}
function snapshotDisplayBudget() {
  const rect = canvas ? canvas.getBoundingClientRect() : { width: 640, height: 360 };
  const width = Math.max(1, Number(rect.width) || 640);
  const height = Math.max(1, Number(rect.height) || 360);
  const zoom = Math.max(0.4, Math.min(2.5, Number(state.view.zoom) || 1));
  // A zoomed view has a smaller world-space viewport and can use more of its
  // available pixels for detail. The Rust display contract clamps these
  // client hints to its own hard safety bounds.
  const maxNodes = Math.max(64, Math.min(4096, Math.floor(width * height * zoom * zoom / 400)));
  const maxEdges = Math.max(64, Math.min(32768, Number(state.render.edgeLimit) || 6000));
  return { maxNodes, maxEdges };
}

function refreshSnapshotForView() {
  if (snapshotBudgetRefreshTimer) clearTimeout(snapshotBudgetRefreshTimer);
  snapshotBudgetRefreshTimer = setTimeout(() => {
    snapshotBudgetRefreshTimer = 0;
    fetchSnapshotForActive();
  }, 180);
}

async function fetchSnapshotForActive() {
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) return;
  if (state.authMode !== "none" && !state.user) return;
  if (!pageIsVisible()) return;
  const source = activeSource();
  if (!source) return;
  const requestKey = sourceRequestKey(source);
  const budget = snapshotDisplayBudget();
  const projectionKey = `all:${budget.maxNodes}:${budget.maxEdges}`;
  const knownSnapshotMeta = state.snapshotMeta.sourceKey === requestKey ? state.snapshotMeta : null;
  if (source.kind === "workspace" && state.snapshot) {
    const savedAtMs = workspaceSnapshotSavedAtMs(source);
    if (savedAtMs > 0 && knownSnapshotMeta && knownSnapshotMeta.savedAtMs >= savedAtMs &&
        knownSnapshotMeta.projectionKey === projectionKey) {
      return;
    }
  }
  if (snapshotFetchInFlight) {
    snapshotFetchQueued = true;
    return;
  }
  snapshotFetchInFlight = true;
  state.lastSnapshotPollAt = Date.now();
  let clearGraph = false;
  let url = "";
  let fetcher = fetch;
  if (source.kind === "workspace") {
    const sameProjection = knownSnapshotMeta && knownSnapshotMeta.projectionKey === projectionKey;
    url = buildWorkspaceApiUrl(source.workspace, "/snapshot", {
      projection: "display",
      max_nodes: budget.maxNodes,
      max_edges: budget.maxEdges,
      if_saved_after_ms: sameProjection && knownSnapshotMeta.savedAtMs > 0 ? knownSnapshotMeta.savedAtMs : undefined
    });
    fetcher = runtimeFetch;
  } else {
    url = `/api/snapshot?addr=${encodeURIComponent(source.addr)}&network_id=${encodeURIComponent(source.networkId)}&projection=display&max_nodes=${budget.maxNodes}&max_edges=${budget.maxEdges}`;
    if (source.nodeId) {
      url += `&node_id=${encodeURIComponent(source.nodeId)}`;
    }
  }
  try {
    const res = await fetcher(url);
    if (res.status === 204) {
      return;
    }
    if (!res.ok) {
      clearGraph = true;
    } else {
      const data = await res.json();
      if (!data.snapshot_json) {
        clearGraph = true;
      } else {
        const snapshot = JSON.parse(data.snapshot_json);
        if (data.display_snapshots && typeof data.display_snapshots === "object") {
          snapshot.display_snapshots = data.display_snapshots;
        }
        const currentKey = sourceRequestKey(activeSource());
        if (requestKey === currentKey) {
          const candidateSequence = displaySnapshotSequence(snapshot);
          const currentSequence = displaySnapshotSequence(state.snapshot);
          // A delayed response may arrive after a newer poll. Do not replace
          // stable geometry with an older partial view.
          if (candidateSequence < currentSequence) {
            return;
          }
          state.snapshotFailures = 0;
          state.snapshot = snapshot;
          state.snapshotMeta = {
            sourceKey: requestKey,
            savedAtMs: source.kind === "workspace" ? Number(data.saved_at_ms || workspaceSnapshotSavedAtMs(source) || 0) || 0 : 0,
            projectionKey
          };
          syncControlsToSnapshot(snapshot);
          const rebuild = () => {
            const latestKey = sourceRequestKey(activeSource());
            if (latestKey === requestKey) {
              rebuildGraph();
            }
          };
          if (typeof window.requestIdleCallback === "function") {
            window.requestIdleCallback(rebuild, {
              timeout: 50
            });
          } else {
            setTimeout(rebuild, 0);
          }
        } else {
          snapshotFetchQueued = true;
        }
      }
    }
  } catch (_) {
    clearGraph = true;
  } finally {
    if (clearGraph) {
      const currentKey = sourceRequestKey(activeSource());
      if (currentKey === requestKey) {
        state.snapshotFailures = (state.snapshotFailures || 0) + 1;
        // Keep the last rendered graph through brief transport hiccups.
        // Retain the last committed graph through transport/runtime hiccups.
        // A source change or a valid replacement will explicitly rebuild it;
        // transient failures must not make anatomy blink out of existence.
      }
    }
    snapshotFetchInFlight = false;
    if (snapshotFetchQueued) {
      snapshotFetchQueued = false;
      scheduleMicrotask(() => {
        fetchSnapshotForActive();
      });
    }
  }
}
function snapshotPollIntervalMs() {
  return getActivePlaying() ? SNAPSHOT_POLL_PLAYING_MS : SNAPSHOT_POLL_IDLE_MS;
}

function displaySnapshotSequence(snapshot) {
  const views = snapshot && snapshot.display_snapshots;
  if (views && typeof views === "object") {
    return Object.values(views).reduce((highest, view) => Math.max(highest, Number(view && view.sequence || 0) || 0), 0);
  }
  return Number(snapshot && snapshot.t || 0) || 0;
}

function pollSnapshot() {
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) return;
  if (state.authMode !== "none" && !state.user) return;
  if (!pageIsVisible()) return;
  if (!activeSource()) return;
  const now = Date.now();
  if (now - state.lastSnapshotPollAt < snapshotPollIntervalMs()) return;
  state.lastSnapshotPollAt = now;
  fetchSnapshotForActive();
}
async function pollActivity() {
  if (state.authMode !== "none" && !hasAarnnObserveAccess()) return;
  if (state.authMode !== "none" && !state.user) return;
  if (!pageIsVisible()) return;
  const source = activeSource();
  if (!source) return;
  if (activityFetchInFlight) {
    activityFetchQueued = true;
    return;
  }
  activityFetchInFlight = true;
  const requestSeq = ++activityRequestSeq;
  const requestKey = sourceRequestKey(source);
  let url = "";
  let fetcher = fetch;
  if (source.kind === "workspace") {
    url = buildWorkspaceApiUrl(source.workspace, "/activity");
    fetcher = runtimeFetch;
  } else {
    url = `/api/activity?addr=${encodeURIComponent(source.addr)}&network_id=${encodeURIComponent(source.networkId)}`;
    if (source.nodeId) {
      url += `&node_id=${encodeURIComponent(source.nodeId)}`;
    }
  }
  try {
    const res = await fetcher(url);
    if (!res.ok) return;
    const data = await res.json();
    const activity = source.kind === "workspace" ? normalizeActivityPayload(data.activity) : normalizeActivityPayload(data);
    const currentSource = activeSource();
    if (requestSeq === activityRequestSeq && requestKey === sourceRequestKey(currentSource)) {
      state.activity = activity;
      if (state.fpv.scene) {
        state.fpv.activeNodeIds = fpvActiveNodeIds(state.fpv.scene);
        drawFpvMap();
      }
      pushInstrumentationFrame(activity);
      pushNeuromodSample(activity.neuromod);
      drawNeuromodPanel();
      drawNetwork();
      renderPlacement();
    } else {
      activityFetchQueued = true;
    }
  } catch (_) {}
  finally {
    activityFetchInFlight = false;
    if (activityFetchQueued) {
      activityFetchQueued = false;
      scheduleMicrotask(() => {
        pollActivity();
      });
    }
  }
}
function buildGraph(snapshot, layout) {
  const contractGraph = buildContractGraph(snapshot, layout);
  if (contractGraph) return contractGraph;
  const net = snapshot.net || {};
  const meta = getActiveNetworkMeta();
  const wIn = snapshot.w_in || {
    rows: 0,
    cols: 0,
    data: []
  };

  // Use global layer count if available to ensure consistent layout across nodes
  const globalLayers = meta ? meta.num_layers : 0;
  const localHiddenCount = snapshot.w_hh_fwd ? snapshot.w_hh_fwd.length + 1 : 1;
  const hiddenCount = globalLayers > 0 ? globalLayers - 1 : localHiddenCount;
  const hiddenSizes = [];
  if (localHiddenCount > 0) {
    hiddenSizes.push(wIn.rows);
    for (let i = 1; i < localHiddenCount; i += 1) {
      const mat = snapshot.w_hh_fwd[i - 1];
      hiddenSizes.push(mat ? mat.rows : 0);
    }
  }
  // Pad hiddenSizes if local count is less than global
  while (hiddenSizes.length < hiddenCount) {
    hiddenSizes.push(0);
  }
  const sensoryCount = net.num_sensory_neurons || wIn.cols || 0;
  const outputCount = net.num_output_neurons || (snapshot.w_out ? snapshot.w_out.rows : 0);
  const nodes = layout === "conventional" ? buildConventionalNodes(sensoryCount, hiddenSizes, outputCount) : buildAarnnNodes(snapshot, sensoryCount, hiddenSizes, outputCount);
  const edges = [];
  const edgeLimit = state.render.edgeLimit || 6000;
  const weightThreshold = state.render.fullTopology ? 0.0 : state.render.weightThreshold !== undefined ? state.render.weightThreshold : 0.05;
  if (state.render.fullTopology && snapshot.p_in) {
    addEdgesFromPresence(edges, nodes.sensory, nodes.hidden[0] || [], snapshot.p_in, edgeLimit);
  } else {
    addEdgesFromMatrix(edges, nodes.sensory, nodes.hidden[0] || [], wIn, weightThreshold, edgeLimit);
  }
  if (snapshot.w_hh_fwd) {
    snapshot.w_hh_fwd.forEach((mat, idx) => {
      const presence = snapshot.p_fwd ? snapshot.p_fwd[idx] : null;
      if (state.render.fullTopology && presence) {
        addEdgesFromPresence(edges, nodes.hidden[idx] || [], nodes.hidden[idx + 1] || [], presence, edgeLimit);
      } else {
        addEdgesFromMatrix(edges, nodes.hidden[idx] || [], nodes.hidden[idx + 1] || [], mat, weightThreshold, edgeLimit);
      }
    });
  }
  if (snapshot.w_hh_rec) {
    snapshot.w_hh_rec.forEach((mat, idx) => {
      const presence = snapshot.p_rec ? snapshot.p_rec[idx] : null;
      if (state.render.fullTopology && presence) {
        addEdgesFromPresence(edges, nodes.hidden[idx] || [], nodes.hidden[idx] || [], presence, edgeLimit);
      } else {
        addEdgesFromMatrix(edges, nodes.hidden[idx] || [], nodes.hidden[idx] || [], mat, 0.6, edgeLimit);
      }
    });
  }
  if (snapshot.w_out) {
    if (state.render.fullTopology && snapshot.p_out) {
      addEdgesFromPresence(edges, nodes.hidden[hiddenSizes.length - 1] || [], nodes.output, snapshot.p_out, edgeLimit);
    } else {
      addEdgesFromMatrix(edges, nodes.hidden[hiddenSizes.length - 1] || [], nodes.output, snapshot.w_out, weightThreshold, edgeLimit);
    }
  }
  return {
    nodes,
    edges
  };
}
function displayIdKey(id) {
  if (!id || typeof id !== "object") return "";
  // Schema 2 encodes u64 identities as decimal strings. Accept safe legacy
  // numbers only: a rounded identity must never select another neuron's tree.
  const value = typeof id.value === "string" ? id.value : Number.isSafeInteger(id.value) ? String(id.value) : "";
  const generation = Number(id.generation);
  if (!/^[1-9][0-9]*$/.test(value) || !Number.isSafeInteger(generation) || generation <= 0) return "";
  return `${value}:${generation}`;
}
function stableNeuronColour(id, variant = 0, colourSlot = null) {
  if (Number.isFinite(Number(colourSlot))) {
    const hue = ((Number(colourSlot) * 137.508) % 360 + variant * 360 + 360) % 360;
    return `hsl(${hue.toFixed(1)} 72% 55%)`;
  }
  const key = typeof id === "string" ? id : displayIdKey(id);
  let hash = 2166136261;
  for (let index = 0; index < key.length; index += 1) {
    hash ^= key.charCodeAt(index);
    hash = Math.imul(hash, 16777619);
  }
  const hue = (((hash >>> 0) % 3600) / 10 + variant * 360 + 360) % 360;
  return `hsl(${hue.toFixed(1)} 72% 55%)`;
}
function buildContractGraph(snapshot, layout) {
  const views = snapshot && snapshot.display_snapshots;
  const key = layout === "conventional" ? "synthetic_columns" : "anatomical";
  const view = views && typeof views === "object" ? views[key] : null;
  if (!view || !Array.isArray(view.nodes) || view.nodes.length === 0) return null;
  if (key === "anatomical" && String(view.provenance || "").toLowerCase() === "unavailable") return null;
  const grouped = {
    sensory: [],
    hidden: [],
    output: [],
    early: []
  };
  const byId = new Map();
  const counters = new Map();
  const roleName = value => String(value || "").toLowerCase();
  const region = view.coverage && view.coverage.region;
  // One immutable local frame for somas, paths, contacts and the membrane.
  // Never clamp individual samples: doing so creates artificial boundary pipes.
  const pivot = key === "anatomical" && region ? (view.coverage.membrane ? view.coverage.membrane.centre_mm : {
    x: (Number(region.min.x) + Number(region.max.x)) / 2,
    y: (Number(region.min.y) + Number(region.max.y)) / 2,
    z: (Number(region.min.z) + Number(region.max.z)) / 2
  }) : { x: 0, y: 0, z: 0 };
  const boundedPoint = point => ({
    x: Number(point.x) - pivot.x,
    y: (key === "anatomical" ? -1 : 1) * (Number(point.y) - pivot.y),
    z: Number(point.z) - pivot.z
  });
  view.nodes.forEach(node => {
    if (!displayIdKey(node.id)) return;
    const role = roleName(node.role);
    const bucket = role === "sensory" ? "sensory" : role === "output" ? "output" : role === "hidden" || role === "unassigned" ? "hidden" : null;
    if (!bucket) return;
    const layer = node.layer === null || node.layer === undefined ? 0 : Number(node.layer) || 0;
    const counterKey = `${bucket}:${layer}`;
    const index = counters.get(counterKey) || 0;
    counters.set(counterKey, index + 1);
    const position = boundedPoint(node.position_mm);
    const mapped = {
      x: Number(position.x || 0),
      y: Number(position.y || 0),
      z: Number(position.z || 0),
      kind: bucket,
      layer: bucket === "hidden" ? layer : undefined,
      index,
      id: displayIdKey(node.id),
      colourSlot: Number.isFinite(Number(node.colour_slot)) ? Number(node.colour_slot) : null,
      somaRadiusMM: Number.isFinite(Number(node.soma_radius_mm)) ? Number(node.soma_radius_mm) : null
    };
    if (bucket === "hidden") {
      while (grouped.hidden.length <= layer) grouped.hidden.push([]);
      grouped.hidden[layer].push(mapped);
    } else {
      grouped[bucket].push(mapped);
    }
    byId.set(displayIdKey(node.id), mapped);
  });
  if (!grouped.sensory.length && !grouped.output.length && !grouped.hidden.length) return null;
  const edges = [];
  (Array.isArray(view.edges) ? view.edges : []).forEach(edge => {
    const from = byId.get(displayIdKey(edge.source));
    const to = byId.get(displayIdKey(edge.target));
    if (!from || !to) return;
    edges.push({
      from,
      to,
      weight: Number(edge.multiplicity || 1),
      kind: edge.kind || "connection",
      geometry: "edge",
      points: Array.isArray(edge.points_mm) ? edge.points_mm.map(boundedPoint) : []
    });
  });
  // Branch paths are first class display geometry. They are emitted as
  // owner-local visual edges so the same contract renders unsynapsed axons
  // and dendrites as well as complete synaptic routes.
  (Array.isArray(view.paths) ? view.paths : []).forEach(path => {
    const owner = byId.get(displayIdKey(path.owner));
    if (!owner || !Array.isArray(path.points_mm) || path.points_mm.length < 2) return;
    edges.push({
      from: owner,
      to: owner,
      weight: 1,
      kind: String(path.kind || "anatomical_path").toLowerCase(),
      geometry: "path",
      radius: Number(path.radius_mm || 0),
      points: path.points_mm.map(boundedPoint)
    });
  });
  const markers = (Array.isArray(view.markers) ? view.markers : []).map(marker => ({
    id: displayIdKey(marker.id),
    kind: String(marker.kind || "synapse").toLowerCase(),
    position: boundedPoint(marker.position_mm)
  }));
  return {
    nodes: grouped,
    edges,
    markers,
    displayContract: view,
    membrane: key === "anatomical" && view.coverage && view.coverage.membrane ? {
      centre: boundedPoint(view.coverage.membrane.centre_mm),
      radii: view.coverage.membrane.radii_mm
    } : null,
    coverageRegion: key === "anatomical" && region ? { min: boundedPoint(region.min), max: boundedPoint(region.max) } : null
  };
}
function topologyHasNodes(topo) {
  if (!topo || typeof topo !== "object") return false;
  const layers = Array.isArray(topo.layers) ? topo.layers : [];
  const sensory = Array.isArray(topo.sensory_nodes) ? topo.sensory_nodes : [];
  const output = Array.isArray(topo.output_nodes) ? topo.output_nodes : [];
  const early = Array.isArray(topo.early_cells) ? topo.early_cells : [];
  const hasHidden = layers.some(layer => Array.isArray(layer) && layer.length > 0);
  return hasHidden || sensory.length > 0 || output.length > 0 || early.length > 0;
}
function cloneAarnnNodes(nodes) {
  const cloneNode = node => ({
    ...node
  });
  return {
    sensory: Array.isArray(nodes === null || nodes === void 0 ? void 0 : nodes.sensory) ? nodes.sensory.map(cloneNode) : [],
    hidden: Array.isArray(nodes === null || nodes === void 0 ? void 0 : nodes.hidden) ? nodes.hidden.map(layer => Array.isArray(layer) ? layer.map(cloneNode) : []) : [],
    output: Array.isArray(nodes === null || nodes === void 0 ? void 0 : nodes.output) ? nodes.output.map(cloneNode) : [],
    early: Array.isArray(nodes === null || nodes === void 0 ? void 0 : nodes.early) ? nodes.early.map(cloneNode) : []
  };
}
function buildAarnnNodes(snapshot, sensoryCount, hiddenSizes, outputCount) {
  const previousAarnnNodes = state.graph && state.render.layout === "aarnn" && state.graph.nodes ? state.graph.nodes : null;
  if (topologyHasNodes(snapshot.topo)) {
    const earlyCells = Array.isArray(snapshot.topo.early_cells) ? snapshot.topo.early_cells : [];
    const topoSensory = Array.isArray(snapshot.topo.sensory_nodes) ? snapshot.topo.sensory_nodes : [];
    const topoOutput = Array.isArray(snapshot.topo.output_nodes) ? snapshot.topo.output_nodes : [];
    const topoHidden = Array.isArray(snapshot.topo.layers) ? snapshot.topo.layers : [];
    const topoHasPartialIo = topoSensory.length > 0 && topoSensory.length < sensoryCount || topoOutput.length > 0 && topoOutput.length < outputCount;
    const topoHasPartialHidden = topoHidden.length > 0 && (topoHidden.length < hiddenSizes.length || topoHidden.some((layer, idx) => Array.isArray(layer) && Number(hiddenSizes[idx] || 0) > 0 && layer.length < Number(hiddenSizes[idx] || 0)));
    if (previousAarnnNodes) {
      const prevSensory = Array.isArray(previousAarnnNodes.sensory) ? previousAarnnNodes.sensory.length : 0;
      const prevOutput = Array.isArray(previousAarnnNodes.output) ? previousAarnnNodes.output.length : 0;
      const prevHidden = Array.isArray(previousAarnnNodes.hidden) ? previousAarnnNodes.hidden : [];
      const hiddenShapeMatches = prevHidden.length === hiddenSizes.length && prevHidden.every((layer, idx) => (Array.isArray(layer) ? layer.length : 0) === Number(hiddenSizes[idx] || 0));
      if ((topoHasPartialIo || topoHasPartialHidden) && prevSensory === sensoryCount && prevOutput === outputCount && hiddenShapeMatches) {
        return cloneAarnnNodes(previousAarnnNodes);
      }
    }
    return {
      sensory: snapshot.topo.sensory_nodes.map((n, index) => ({
        x: n.x,
        y: n.y,
        kind: "sensory",
        index
      })),
      output: snapshot.topo.output_nodes.map((n, index) => ({
        x: n.x,
        y: n.y,
        kind: "output",
        index
      })),
      hidden: snapshot.topo.layers.map((layer, layerIndex) => layer.map((n, index) => ({
        x: n.x,
        y: n.y,
        kind: "hidden",
        layer: layerIndex,
        index
      }))),
      early: earlyCells.map((n, index) => {
        const maturation = Math.max(1, Number(n.maturation_ms || 0));
        const age = Number(n.age_ms || 0);
        return {
          x: Number(n.x || 0),
          y: Number(n.y || 0),
          z: Number(n.z || 0),
          tx: Number(n.target_x || n.x || 0),
          ty: Number(n.target_y || n.y || 0),
          tz: Number(n.target_z || n.z || 0),
          kind: "early",
          index,
          id: Number(n.id || index),
          phase: typeof n.phase === "string" ? n.phase : "specification",
          progress: Math.max(0, Math.min(1, age / maturation)),
          sourceLayer: Number.isFinite(Number(n.source_layer)) ? Number(n.source_layer) : 0,
          sourceParent: Number.isFinite(Number(n.source_parent)) ? Number(n.source_parent) : 0,
          targetLayer: Number.isFinite(Number(n.target_layer)) ? Number(n.target_layer) : 0,
          targetTypeName: typeof n.target_type_name === "string" && n.target_type_name ? n.target_type_name : "unassigned",
          regionName: typeof n.region_name === "string" ? n.region_name : ""
        };
      })
    };
  }
  if (previousAarnnNodes) {
    const prevSensory = Array.isArray(previousAarnnNodes.sensory) ? previousAarnnNodes.sensory.length : 0;
    const prevOutput = Array.isArray(previousAarnnNodes.output) ? previousAarnnNodes.output.length : 0;
    const prevHidden = Array.isArray(previousAarnnNodes.hidden) ? previousAarnnNodes.hidden : [];
    const hiddenShapeMatches = prevHidden.length === hiddenSizes.length && prevHidden.every((layer, idx) => (Array.isArray(layer) ? layer.length : 0) === Number(hiddenSizes[idx] || 0));
    if (prevSensory === sensoryCount && prevOutput === outputCount && hiddenShapeMatches) {
      return cloneAarnnNodes(previousAarnnNodes);
    }
  }
  return {
    sensory: createRingNodes(sensoryCount, 0.65, 0, {
      kind: "sensory"
    }),
    hidden: hiddenSizes.map((sz, idx) => createRingNodes(sz, 0.2 + idx * 0.07, 0, {
      kind: "hidden",
      layer: idx
    })),
    output: createRingNodes(outputCount, 0.65, Math.PI / 8, {
      kind: "output"
    }),
    early: []
  };
}
function buildConventionalNodes(sensoryCount, hiddenSizes, outputCount) {
  const totalColumns = hiddenSizes.length + 2;
  const xPositions = [];
  for (let i = 0; i < totalColumns; i += 1) {
    const ratio = totalColumns === 1 ? 0 : i / (totalColumns - 1);
    xPositions.push(-0.9 + ratio * 1.8);
  }
  return {
    sensory: createColumnNodes(sensoryCount, xPositions[0], 0.75, {
      kind: "sensory"
    }),
    hidden: hiddenSizes.map((sz, idx) => createColumnNodes(sz, xPositions[idx + 1], 0.75, {
      kind: "hidden",
      layer: idx
    })),
    output: createColumnNodes(outputCount, xPositions[totalColumns - 1], 0.75, {
      kind: "output"
    })
  };
}
function createRingNodes(count, radius, phase = 0, meta = {}) {
  const nodes = [];
  if (!count) return nodes;
  for (let i = 0; i < count; i += 1) {
    const angle = phase + i / count * Math.PI * 2;
    nodes.push({
      x: Math.cos(angle) * radius,
      y: Math.sin(angle) * radius,
      ...meta,
      index: i
    });
  }
  return nodes;
}
function createColumnNodes(count, x, span, meta = {}) {
  const nodes = [];
  if (!count) return nodes;
  if (count === 1) {
    nodes.push({
      x,
      y: 0,
      ...meta,
      index: 0
    });
    return nodes;
  }
  for (let i = 0; i < count; i += 1) {
    const t = i / (count - 1);
    nodes.push({
      x,
      y: -span + t * (span * 2),
      ...meta,
      index: i
    });
  }
  return nodes;
}
function addEdgesFromMatrix(edges, fromNodes, toNodes, mat, threshold, limit) {
  if (!mat || !mat.data) return;
  const rows = mat.rows || 0;
  const cols = mat.cols || 0;
  for (let r = 0; r < rows; r += 1) {
    for (let c = 0; c < cols; c += 1) {
      const idx = r * cols + c;
      const w = mat.data[idx];
      if (Math.abs(w) < threshold) continue;
      if (edges.length >= limit) return;
      const from = fromNodes[c];
      const to = toNodes[r];
      if (!from || !to) continue;
      edges.push({
        from,
        to,
        weight: w
      });
    }
  }
}
function addEdgesFromPresence(edges, fromNodes, toNodes, mat, limit) {
  if (!mat || !mat.data) return;
  const rows = mat.rows || 0;
  const cols = mat.cols || 0;
  for (let r = 0; r < rows; r += 1) {
    for (let c = 0; c < cols; c += 1) {
      const idx = r * cols + c;
      const w = mat.data[idx];
      if (!w) continue;
      if (edges.length >= limit) return;
      const from = fromNodes[c];
      const to = toNodes[r];
      if (!from || !to) continue;
      edges.push({
        from,
        to,
        weight: w
      });
    }
  }
}
function resizeCanvas() {
  if (!supportsCanvas2d) return;
  const rect = canvas.getBoundingClientRect();
  const ratio = window.devicePixelRatio || 1;
  canvas.width = rect.width * ratio;
  canvas.height = rect.height * ratio;
  ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
  drawNetwork();
}
window.addEventListener("resize", resizeCanvas);
function cullScreenSpaceNodes(nodes, project, width, height, spacing) {
  const candidates = [];
  let order = 0;
  [nodes.sensory, ...nodes.hidden, nodes.output].forEach(layer => {
    layer.forEach(node => {
      const screen = project(node);
      const currentOrder = order++;
      if (![screen.x, screen.y].every(Number.isFinite) ||
          screen.x < -spacing || screen.y < -spacing ||
          screen.x > width + spacing || screen.y > height + spacing) return;
      candidates.push({
        node,
        screen,
        order: currentOrder,
        depth: Number.isFinite(Number(node.z)) ? Number(node.z) : 0
      });
    });
  });

  // The canvas view is orthographic in x/y. Use z only to select which
  // coincident glyph represents the frontmost neuron, then retain one glyph
  // per screen-space footprint. The underlying network and its graph remain
  // complete; this set is used only by the presentation layer.
  candidates.sort((left, right) => right.depth - left.depth || left.order - right.order);
  const cells = new Map();
  const visible = new Set();
  const cellSize = Math.max(1, spacing);
  const minimumDistanceSquared = spacing * spacing;
  for (const candidate of candidates) {
    const cellX = Math.floor(candidate.screen.x / cellSize);
    const cellY = Math.floor(candidate.screen.y / cellSize);
    let occluded = false;
    for (let x = cellX - 1; x <= cellX + 1 && !occluded; x += 1) {
      for (let y = cellY - 1; y <= cellY + 1 && !occluded; y += 1) {
        const occupants = cells.get(`${x}:${y}`) || [];
        occluded = occupants.some(point => {
          const dx = point.x - candidate.screen.x;
          const dy = point.y - candidate.screen.y;
          return dx * dx + dy * dy < minimumDistanceSquared;
        });
      }
    }
    if (occluded) continue;
    visible.add(candidate.node);
    const key = `${cellX}:${cellY}`;
    const occupants = cells.get(key) || [];
    occupants.push(candidate.screen);
    cells.set(key, occupants);
  }
  return visible;
}
function drawNetwork() {
  const frameStartedAt = performance.now();
  const now = frameStartedAt;
  if (state.render.visualizationAuto && visualizationPolicy && now - state.visualization.lastMeasuredAt >= 250) {
    state.visualization.lastMeasuredAt = now;
    const nextStage = visualizationPolicy.update(
      state.render.visualizationStage,
      state.view.zoom,
      state.visualization.latencyMs,
      maximumVisualizationStage(),
      now - state.visualization.lastStageChangeAt
    );
    if (nextStage !== state.render.visualizationStage) {
      const oldLayout = state.render.layout;
      state.render.visualizationStage = nextStage;
      state.render.layout = nextStage <= 3 ? "conventional" : "aarnn";
      state.visualization.lastStageChangeAt = now;
      saveRenderSettings();
      syncVisualizationControls();
      updateNetworkViewLayout();
      if (state.snapshot) state.graph = buildGraph(state.snapshot, state.render.layout);
      if (oldLayout !== state.render.layout && state.render.layout === "conventional") state.view.rotation = 0;
    }
  }
  const visualStage = resolvedVisualizationStage();
  if (!supportsCanvas2d) {
    if (edgeCountEl) {
      edgeCountEl.textContent = "0";
    }
    state.instrumentation.screenNodes = [];
    renderInstrumentation();
    return;
  }
  const rect = canvas.getBoundingClientRect();
  ctx.clearRect(0, 0, rect.width, rect.height);
  if (!state.graph) {
    edgeCountEl.textContent = "0";
    state.instrumentation.screenNodes = [];
    renderInstrumentation();
    return;
  }
  const {
    nodes,
    edges,
    markers = []
  } = state.graph;
  const centerX = rect.width / 2;
  const centerY = rect.height / 2;
  const radius = Math.min(rect.width, rect.height) * 0.32 * state.view.zoom;
  const cosR = Math.cos(state.view.rotation);
  const sinR = Math.sin(state.view.rotation);
  const screenNodes = [];
  const activityForNode = node => {
    const activity = state.activity || {};
    if (!node) return 0;
    if (node.kind === "sensory") {
      return ((activity.sensory && activity.sensory.indices) || []).includes(node.index) ? 1 : 0;
    }
    if (node.kind === "output") {
      return ((activity.output && activity.output.indices) || []).includes(node.index) ? 1 : 0;
    }
    const layer = Number(node.layer || 0);
    return ((activity.hidden && activity.hidden[layer] && activity.hidden[layer].indices) || []).includes(node.index) ? 1 : 0;
  };

  // Fill and clip against the same published membrane, never a moving
  // hull of the currently loaded subset of somas.
  const project = point => {
    const r = rotate(point.x, point.y, cosR, sinR);
    return { x: centerX + state.view.offsetX + r.x * radius, y: centerY + state.view.offsetY + r.y * radius };
  };
  const visibleScreenNodes = cullScreenSpaceNodes(
    nodes,
    project,
    rect.width,
    rect.height,
    visualStage >= 8 ? 12 : visualStage >= 4 ? 3 : 1
  );
  const membraneHull = anatomicalMembraneHull(state.graph, project);
  if (membraneHull) {
    ctx.beginPath();
    ctx.moveTo(membraneHull[0].x, membraneHull[0].y);
    membraneHull.slice(1).forEach(p => ctx.lineTo(p.x, p.y));
    ctx.closePath();
    ctx.fillStyle = "rgba(120,145,190,0.10)";
    ctx.fill();
  }
  if (membraneHull) {
    ctx.save();
    ctx.beginPath();
    ctx.moveTo(membraneHull[0].x, membraneHull[0].y);
    for (let i = 1; i < membraneHull.length; i += 1) ctx.lineTo(membraneHull[i].x, membraneHull[i].y);
    ctx.closePath();
    ctx.clip();
  }
  const usedStraightSources = new Set();
  const usedStraightTargets = new Set();
  edges.forEach(edge => {
    if ((edge.from && !visibleScreenNodes.has(edge.from)) ||
        (edge.to && !visibleScreenNodes.has(edge.to))) return;
    const kind = String(edge.kind || "").toLowerCase();
    const anatomicalPath = kind.includes("axon") || kind.includes("dendrite");
    const physicalPath = edge.geometry === "path";
    if (visualStage === 1 || visualStage === 4) return;
    if (visualStage <= 6 && physicalPath) return;
    if (visualStage >= 7 && !physicalPath) return;
    if (visualStage === 5) {
      const sourceID = edge.from && edge.from.id;
      const targetID = edge.to && edge.to.id;
      if (!sourceID || !targetID || usedStraightSources.has(sourceID) || usedStraightTargets.has(targetID)) return;
      usedStraightSources.add(sourceID);
      usedStraightTargets.add(targetID);
    }
    if (visualStage >= 7 && !((state.graph.displayContract && state.graph.displayContract.coverage) || {}).volumetric_clearance_verified) return;
    const route = visualStage <= 6
      ? [edge.from, edge.to]
      : Array.isArray(edge.points) && edge.points.length >= 2 ? edge.points : [edge.from, edge.to];
    const screen = route.map(point => {
      const rotated = rotate(point.x, point.y, cosR, sinR);
      return {
        x: centerX + state.view.offsetX + rotated.x * radius,
        y: centerY + state.view.offsetY + rotated.y * radius
      };
    });
    const colour = anatomicalPath
      ? stableNeuronColour(edge.from && edge.from.id, kind.includes("axon") ? 0.055 : -0.055, edge.from && edge.from.colourSlot)
      : "rgba(25, 224, 115, 0.35)";
    if (visualStage >= 8 && anatomicalPath && edge.radius > 0) {
      const halfWidth = Math.max(1.8, Math.min(9, edge.radius * radius * 1.8));
      drawTubePolygon(screen, halfWidth, colour, 0.94);
      const activity = activityForNode(edge.from);
      if (activity > 0) drawTubePolygon(screen, halfWidth, "rgba(255,255,255,0.38)", activity);
      return;
    }
    ctx.lineWidth = 1;
    ctx.strokeStyle = colour;
    if (kind.includes("route")) ctx.globalAlpha = 0.58;
    ctx.beginPath();
    ctx.moveTo(screen[0].x, screen[0].y);
    for (let index = 1; index < screen.length; index += 1) {
      ctx.lineTo(screen[index].x, screen[index].y);
    }
    ctx.stroke();
    ctx.globalAlpha = 1;
  });
  if (visualStage >= 9 && state.graph.displayContract &&
      state.graph.displayContract.coverage && state.graph.displayContract.coverage.volumetric_clearance_verified) markers.forEach(marker => {
    const rotated = rotate(marker.position.x, marker.position.y, cosR, sinR);
    const x = centerX + state.view.offsetX + rotated.x * radius;
    const y = centerY + state.view.offsetY + rotated.y * radius;
    const kind = marker.kind;
    const colour = kind.includes("bouton") ? "#ffb84a" : kind.includes("postsynaptic") ? "#8fd8ff" : "#fff0a8";
    const markerRadius = kind.includes("synapse") && !kind.includes("post") ? 3.6 : 2.8;
    ctx.beginPath();
    ctx.arc(x, y, markerRadius, 0, Math.PI * 2);
    ctx.fillStyle = colour;
    ctx.fill();
  });
  const active = state.activity || {};
  const sensoryActive = active.sensory ? active.sensory.indices || [] : [];
  const hiddenActive = active.hidden || [];
  const outputActive = active.output ? active.output.indices || [] : [];
  const somaRadii = new Map((state.graph.displayContract && state.graph.displayContract.nodes || [])
    .map(node => [displayIdKey(node.id), Number(node.soma_radius_mm)]));
  drawNodes(nodes.sensory, centerX, centerY, radius, "#3b6fc4", sensoryActive, cosR, sinR, screenNodes, true, visibleScreenNodes, visualStage, somaRadii);
  nodes.hidden.forEach((layer, idx) => {
    const activeIdx = hiddenActive[idx] ? hiddenActive[idx].indices || [] : [];
    drawNodes(layer, centerX, centerY, radius, "#ff9b3c", activeIdx, cosR, sinR, screenNodes, true, visibleScreenNodes, visualStage, somaRadii);
  });
  drawEarlyNodes(nodes.early || [], centerX, centerY, radius, cosR, sinR, screenNodes);
  drawNodes(nodes.output, centerX, centerY, radius, "#ffd37a", outputActive, cosR, sinR, screenNodes, true, visibleScreenNodes, visualStage, somaRadii);

  if (membraneHull) ctx.restore();
  // Draw region labels if enabled
  if (state.render.showRegionLabels && state.snapshot && state.snapshot.net && state.snapshot.net.brain_regions) {
    ctx.font = "12px sans-serif";
    ctx.textAlign = "center";
    state.snapshot.net.brain_regions.forEach(region => {
      if (region.center) {
        const r = rotate(region.center[0], region.center[1], cosR, sinR);
        const targetX = centerX + state.view.offsetX + r.x * radius;
        const targetY = centerY + state.view.offsetY + r.y * radius;
        const center2DX = centerX + state.view.offsetX;
        const center2DY = centerY + state.view.offsetY;
        let dirX = targetX - center2DX;
        let dirY = targetY - center2DY;
        const dirMag = Math.sqrt(dirX * dirX + dirY * dirY);
        if (dirMag < 1) {
          dirX = 1;
          dirY = 0;
        } else {
          dirX /= dirMag;
          dirY /= dirMag;
        }
        const desiredX = targetX + dirX * 30;
        const desiredY = targetY + dirY * 30;
        let stable = state.regionLabelStates.get(region.name);
        if (!stable) {
          stable = {
            x: desiredX,
            y: desiredY
          };
          state.regionLabelStates.set(region.name, stable);
        }
        const smoothing = 0.12;
        stable.x = stable.x * (1 - smoothing) + desiredX * smoothing;
        stable.y = stable.y * (1 - smoothing) + desiredY * smoothing;
        const dx = stable.x - targetX;
        const dy = stable.y - targetY;
        const dist = Math.sqrt(dx * dx + dy * dy);
        if (dist > 5) {
          ctx.beginPath();
          ctx.moveTo(stable.x, stable.y);
          ctx.lineTo(targetX, targetY);
          ctx.strokeStyle = "rgba(255, 255, 255, 0.3)";
          ctx.lineWidth = 1;
          ctx.stroke();
        }
        ctx.fillStyle = "rgba(255, 255, 255, 0.85)";
        ctx.fillText(region.name, stable.x, stable.y);
      }
    });
  }
  edgeCountEl.textContent = edges.length.toString();
  state.instrumentation.screenNodes = screenNodes;
  renderInstrumentation();
  const elapsed = Math.max(0, performance.now() - frameStartedAt);
  state.visualization.latencySamples.push(elapsed);
  if (state.visualization.latencySamples.length > 32) state.visualization.latencySamples.shift();
  state.visualization.latencyMs = visualizationPolicy
    ? visualizationPolicy.p95Milliseconds(state.visualization.latencySamples)
    : elapsed;
}
function anatomicalMembraneHull(graph, project) {
  if (graph.membrane) {
    const { centre, radii } = graph.membrane;
    if (![centre.x, centre.y, radii.x, radii.y].every(Number.isFinite) || radii.x <= 0 || radii.y <= 0) return null;
    return Array.from({ length: 96 }, (_, index) => {
      const t = index * Math.PI * 2 / 96;
      return project({ x: centre.x + radii.x * Math.cos(t), y: centre.y + radii.y * Math.sin(t) });
    });
  }
  const r = graph.coverageRegion;
  return r ? [project(r.min), project({ x: r.max.x, y: r.min.y }), project(r.max), project({ x: r.min.x, y: r.max.y })] : null;
}
function drawTubePolygon(points, halfWidth, colour, alpha = 1) {
  if (!Array.isArray(points) || points.length < 2 || !Number.isFinite(halfWidth) || halfWidth <= 0) return;
  // Local faces and round joins remain valid at bends and reversals. A
  // single outline of an entire arbor can self-intersect and fill its bends.
  ctx.beginPath();
  for (let index = 1; index < points.length; index += 1) {
    const a = points[index - 1], b = points[index];
    if (![a.x, a.y, b.x, b.y].every(Number.isFinite)) continue;
    const dx = b.x - a.x, dy = b.y - a.y;
    const length = Math.hypot(dx, dy);
    if (length < 0.0001) continue;
    const nx = -dy / length * halfWidth, ny = dx / length * halfWidth;
    ctx.moveTo(a.x + nx, a.y + ny);
    ctx.lineTo(a.x - nx, a.y - ny);
    ctx.lineTo(b.x - nx, b.y - ny);
    ctx.lineTo(b.x + nx, b.y + ny);
    ctx.closePath();
    ctx.moveTo(a.x + halfWidth, a.y);
    ctx.arc(a.x, a.y, halfWidth, 0, Math.PI * 2);
    ctx.moveTo(b.x + halfWidth, b.y);
    ctx.arc(b.x, b.y, halfWidth, 0, Math.PI * 2);
  }
  ctx.globalAlpha = alpha;
  ctx.fillStyle = colour;
  ctx.fill();
  ctx.globalAlpha = 1;
}
function drawNodes(nodes, cx, cy, radius, baseColor, activeIndices, cosR, sinR, screenNodes = [], includeInInstrumentation = true, visibleNodes = null, stage = resolvedVisualizationStage(), somaRadii = new Map()) {
  const activeSet = new Set(activeIndices);
  nodes.forEach((node, idx) => {
    if (visibleNodes && !visibleNodes.has(node)) return;
    const rotated = rotate(node.x, node.y, cosR, sinR);
    const x = cx + state.view.offsetX + rotated.x * radius;
    const y = cy + state.view.offsetY + rotated.y * radius;
    const active = activeSet.has(idx);
    const selectedLayer = node.kind === "sensory" ? 0 : node.kind === "hidden" ? Number(node.layer || 0) + 1 : state.graph && state.graph.nodes && state.graph.nodes.hidden ? state.graph.nodes.hidden.length + 1 : -1;
    const selected = state.placement.selectedLayers.has(selectedLayer);
    const anatomicalColour = state.render.layout === "aarnn" && node.id ? stableNeuronColour(node.id, 0, node.colourSlot) : baseColor;
    const pixelNeuron = stage <= 2 || (stage >= 4 && stage <= 7);
    const physicalRadius = somaRadii.get(node.id);
    const somaRadius = stage === 3
      ? 1.5
      : stage >= 8 && Number.isFinite(physicalRadius) && physicalRadius > 0
        ? Math.max(0.5, physicalRadius * radius)
        : 0.5;
    ctx.globalAlpha = active ? 1 : 0.48;
    if (pixelNeuron) {
      ctx.fillStyle = active ? "#ffffff" : anatomicalColour;
      ctx.fillRect(Math.round(x), Math.round(y), 1, 1);
    } else {
      ctx.fillStyle = active ? "#ffffff" : anatomicalColour;
      ctx.beginPath();
      ctx.arc(x, y, somaRadius, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.globalAlpha = 1;
    if (selected && !pixelNeuron) {
      ctx.beginPath();
      ctx.arc(x, y, active ? 6.4 : 5.2, 0, Math.PI * 2);
      ctx.strokeStyle = "#fff0a8";
      ctx.lineWidth = 1.8;
      ctx.stroke();
    }
    if (includeInInstrumentation) {
      screenNodes.push({
        targetType: node.kind || "sensory",
        layer: Number.isFinite(node.layer) ? node.layer : 0,
        index: Number.isFinite(node.index) ? node.index : idx,
        x,
        y
      });
    }
  });
}
function drawEarlyNodes(nodes, cx, cy, radius, cosR, sinR, screenNodes = []) {
  nodes.forEach(node => {
    const rotated = rotate(node.x, node.y, cosR, sinR);
    const targetRot = rotate(node.tx, node.ty, cosR, sinR);
    const x = cx + state.view.offsetX + rotated.x * radius;
    const y = cy + state.view.offsetY + rotated.y * radius;
    const tx = cx + state.view.offsetX + targetRot.x * radius;
    const ty = cy + state.view.offsetY + targetRot.y * radius;
    let fill = "#5fb0f5";
    let stroke = "#bde4ff";
    if (node.phase === "migration") {
      fill = "#ad7df0";
      stroke = "#d9b9ff";
    } else if (node.phase === "differentiation") {
      fill = "#e89d67";
      stroke = "#ffd4b3";
    }
    ctx.beginPath();
    ctx.moveTo(x, y);
    ctx.lineTo(tx, ty);
    ctx.strokeStyle = "rgba(190, 210, 255, 0.25)";
    ctx.lineWidth = 1;
    ctx.stroke();
    ctx.beginPath();
    ctx.arc(x, y, 2.8, 0, Math.PI * 2);
    ctx.fillStyle = fill;
    ctx.fill();
    ctx.beginPath();
    ctx.arc(x, y, 3.7, 0, Math.PI * 2 * Math.max(0.08, Math.min(1, node.progress || 0)));
    ctx.strokeStyle = stroke;
    ctx.lineWidth = 1.1;
    ctx.stroke();
    if (Array.isArray(screenNodes)) {
      screenNodes.push({
        targetType: "early",
        layer: Number.isFinite(node.targetLayer) ? node.targetLayer : 0,
        index: Number.isFinite(node.id) ? node.id : node.index,
        x,
        y,
        phase: typeof node.phase === "string" ? node.phase : "specification",
        progress: Number.isFinite(node.progress) ? node.progress : 0,
        ex: Number.isFinite(node.x) ? node.x : 0,
        ey: Number.isFinite(node.y) ? node.y : 0,
        ez: Number.isFinite(node.z) ? node.z : 0,
        tx: Number.isFinite(node.tx) ? node.tx : 0,
        ty: Number.isFinite(node.ty) ? node.ty : 0,
        tz: Number.isFinite(node.tz) ? node.tz : 0,
        sourceLayer: Number.isFinite(node.sourceLayer) ? node.sourceLayer : 0,
        sourceParent: Number.isFinite(node.sourceParent) ? node.sourceParent : 0,
        targetLayer: Number.isFinite(node.targetLayer) ? node.targetLayer : 0,
        targetTypeName: typeof node.targetTypeName === "string" ? node.targetTypeName : "unassigned",
        regionName: typeof node.regionName === "string" ? node.regionName : ""
      });
    }
  });
}
function rotate(x, y, cosR, sinR) {
  return {
    x: x * cosR - y * sinR,
    y: x * sinR + y * cosR
  };
}
function formatGraphTarget(target) {
  if (!target) return "Node";
  if (target.targetType === "early") {
    return `E${target.index}`;
  }
  if (target.targetType === "hidden") {
    return `H${target.layer + 1}:${target.index}`;
  }
  if (target.targetType === "output") {
    return `O${target.index}`;
  }
  return `S${target.index}`;
}
function currentSensoryCount() {
  var _state$snapshot5, _state$graph;
  return Number(((_state$snapshot5 = state.snapshot) === null || _state$snapshot5 === void 0 || (_state$snapshot5 = _state$snapshot5.net) === null || _state$snapshot5 === void 0 ? void 0 : _state$snapshot5.num_sensory_neurons) || ((_state$graph = state.graph) === null || _state$graph === void 0 || (_state$graph = _state$graph.nodes) === null || _state$graph === void 0 || (_state$graph = _state$graph.sensory) === null || _state$graph === void 0 ? void 0 : _state$graph.length) || 0);
}
function currentOutputCount() {
  var _state$snapshot6, _state$graph2;
  return Number(((_state$snapshot6 = state.snapshot) === null || _state$snapshot6 === void 0 || (_state$snapshot6 = _state$snapshot6.net) === null || _state$snapshot6 === void 0 ? void 0 : _state$snapshot6.num_output_neurons) || ((_state$graph2 = state.graph) === null || _state$graph2 === void 0 || (_state$graph2 = _state$graph2.nodes) === null || _state$graph2 === void 0 || (_state$graph2 = _state$graph2.output) === null || _state$graph2 === void 0 ? void 0 : _state$graph2.length) || 0);
}
function currentRasterOutputCount() {
  const frames = state.instrumentation.outputRaster || [];
  const frameRows = frames.reduce((maxRows, frame) => {
    if (!Array.isArray(frame)) return maxRows;
    return Math.max(maxRows, frame.length);
  }, 0);
  return frameRows || currentOutputCount();
}
function currentHiddenCount(layer) {
  var _state$graph3;
  if (!Number.isFinite(layer) || layer < 0) return 0;
  if ((_state$graph3 = state.graph) !== null && _state$graph3 !== void 0 && (_state$graph3 = _state$graph3.nodes) !== null && _state$graph3 !== void 0 && (_state$graph3 = _state$graph3.hidden) !== null && _state$graph3 !== void 0 && _state$graph3[layer]) {
    return Number(state.graph.nodes.hidden[layer].length || 0);
  }
  return 0;
}
function probeMatches(probe, target) {
  if (!probe || !target) return false;
  return probe.targetType === target.targetType && Number(probe.layer || 0) === Number(target.layer || 0) && Number(probe.index || 0) === Number(target.index || 0);
}
function findProbeByTarget(target) {
  return state.instrumentation.probes.find(probe => probeMatches(probe, target)) || null;
}
function setToolStatus(message) {
  setStablePanelLine(toolStatusEl, message);
}
function setWorkspaceFeedback(message, tone = "") {
  if (!workspaceFeedbackEl) return;
  setStablePanelLine(workspaceFeedbackEl, message || "Workspace actions appear here.");
  workspaceFeedbackEl.classList.remove("is-success", "is-error");
  if (tone === "success") workspaceFeedbackEl.classList.add("is-success");
  if (tone === "error") workspaceFeedbackEl.classList.add("is-error");
}
function formatWorkspaceApiError(err, fallback) {
  const fallbackMessage = fallback || "Workspace operation failed.";
  const raw = typeof (err === null || err === void 0 ? void 0 : err.error) === "string" ? err.error.trim() : "";
  const required = Number(err === null || err === void 0 ? void 0 : err.required_tokens);
  if (raw) {
    if (Number.isFinite(required) && required > 0 && /insufficient tokens/i.test(raw)) {
      return `${raw}. Token-gated workspace actions are enabled for this deployment.`;
    }
    return raw;
  }
  if (Number.isFinite(required) && required > 0) {
    return `${fallbackMessage} Requires ${required} tokens.`;
  }
  return fallbackMessage;
}
function updateProbeHint() {
  if (!probeHint) return;
  const count = state.instrumentation.probes.length;
  probeHint.textContent = count ? `${count} live spike probe${count === 1 ? "" : "s"} active. Right-click a node or use the controls above to add more.` : "Right-click a node in the graph to add a spike probe without leaving the canvas.";
}
function syncProbeControls() {
  var _state$graph4;
  if (!probeSourceInput || !probeLayerInput || !probeIndexInput) return;
  const targetType = probeSourceInput.value || "sensory";
  const hidden = targetType === "hidden";
  const maxLayer = Math.max(0, (((_state$graph4 = state.graph) === null || _state$graph4 === void 0 || (_state$graph4 = _state$graph4.nodes) === null || _state$graph4 === void 0 || (_state$graph4 = _state$graph4.hidden) === null || _state$graph4 === void 0 ? void 0 : _state$graph4.length) || 1) - 1);
  const currentLayer = Math.min(maxLayer, Math.max(0, Math.trunc(Number(probeLayerInput.value || 0))));
  probeLayerInput.disabled = !hidden;
  probeLayerInput.max = String(maxLayer);
  probeLayerInput.value = String(hidden ? currentLayer : 0);
  let maxIndex = 0;
  if (targetType === "hidden") {
    maxIndex = Math.max(0, currentHiddenCount(currentLayer) - 1);
  } else if (targetType === "output") {
    maxIndex = Math.max(0, currentOutputCount() - 1);
  } else {
    maxIndex = Math.max(0, currentSensoryCount() - 1);
  }
  probeIndexInput.max = String(maxIndex);
  const currentIndex = Math.min(maxIndex, Math.max(0, Math.trunc(Number(probeIndexInput.value || 0))));
  probeIndexInput.value = String(currentIndex);
  if (addProbeBtn) {
    addProbeBtn.disabled = maxIndex <= 0;
  }
}
function preparePanelCanvas(canvasEl, canvasCtx) {
  if (!canvasEl || !canvasCtx) return null;
  const rect = canvasEl.getBoundingClientRect();
  if (!rect.width || !rect.height) return null;
  const ratio = window.devicePixelRatio || 1;
  const width = Math.max(1, Math.round(rect.width * ratio));
  const height = Math.max(1, Math.round(rect.height * ratio));
  if (canvasEl.width !== width || canvasEl.height !== height) {
    canvasEl.width = width;
    canvasEl.height = height;
  }
  canvasCtx.setTransform(ratio, 0, 0, ratio, 0, 0);
  return {
    width: rect.width,
    height: rect.height
  };
}
function renderEqPanel() {
  if (!eqPanel) return;
  const bands = state.instrumentation.eqBands || [];
  const hasSignal = bands.some(value => value > 0.03);
  if (eqEmpty) {
    eqEmpty.classList.toggle("hidden", hasSignal);
  }
  eqPanel.innerHTML = bands.map((value, index) => {
    const height = Math.max(2, Math.round(value * 88));
    return `<div class="eq-band">
        <div class="eq-band-bar" style="height:${height}px"></div>
        <div class="eq-band-label">B${index + 1}</div>
      </div>`;
  }).join("");
}
function pushNeuromodSample(sample) {
  if (!sample || typeof sample !== "object") return;
  const last = neuromodHistory.length ? neuromodHistory[neuromodHistory.length - 1] : null;
  if (last && last.t_ms === sample.t_ms) return;
  // Synapse energy: the chemical drive delivered across synapses per cell
  // (after modulation); mean axon/dendrite ATP is shown in the chip when known.
  const energy = Number(sample.synapse_drive || 0);
  neuromodHistory.push({
    t_ms: sample.t_ms,
    dopamine: Number(sample.dopamine || 0),
    serotonin: Number(sample.serotonin || 0),
    noradrenaline: Number(sample.noradrenaline || 0),
    acetylcholine: Number(sample.acetylcholine || 0),
    stimuli: Number(sample.stimuli || 0),
    synapse_energy: Number.isFinite(energy) ? energy : 0,
    atp: sample.synapse_energy == null ? null : Number(sample.synapse_energy),
    depth: sample.depth
  });
  while (neuromodHistory.length > NEUROMOD_HISTORY_MAX) neuromodHistory.shift();
}
function drawNeuromodPanel() {
  if (!neuromodCanvas || !neuromodCtx) return;
  const rect = preparePanelCanvas(neuromodCanvas, neuromodCtx);
  if (!rect) return;
  const ctx = neuromodCtx;
  ctx.clearRect(0, 0, rect.width, rect.height);
  ctx.fillStyle = "#171717";
  ctx.fillRect(0, 0, rect.width, rect.height);
  if (!neuromodHistory.length) {
    ctx.fillStyle = "#8a8a8a";
    ctx.font = "12px sans-serif";
    ctx.textAlign = "center";
    ctx.fillText("No neuromodulator data", rect.width / 2, rect.height / 2);
    return;
  }
  const left = 26;
  const top = 18;
  const width = rect.width - left - 8;
  const height = rect.height - top - 8;
  // Levels on 0..3 (baseline 1); stimuli on 0..1; synapse energy normalised to its window maximum.
  const yLevel = value => top + height * (1 - Math.max(0, Math.min(3, value)) / 3);
  const yUnit = value => top + height * (1 - Math.max(0, Math.min(1, value)));
  let energyMax = 0;
  neuromodHistory.forEach(sample => { energyMax = Math.max(energyMax, sample.synapse_energy); });
  ctx.strokeStyle = "rgba(255,255,255,0.12)";
  ctx.lineWidth = 1;
  [0, 1, 2, 3].forEach(level => {
    const y = yLevel(level);
    ctx.beginPath();
    ctx.moveTo(left, y);
    ctx.lineTo(left + width, y);
    ctx.stroke();
    ctx.fillStyle = "#8f8f8f";
    ctx.font = "9px sans-serif";
    ctx.textAlign = "right";
    ctx.fillText(String(level), left - 4, y + 3);
  });
  const n = neuromodHistory.length;
  const xAt = index => left + (n > 1 ? (index / (n - 1)) * width : width);
  NEUROMOD_SERIES.forEach(series => {
    ctx.strokeStyle = series.color;
    ctx.lineWidth = series.scale === "level" ? 1.5 : 1;
    ctx.setLineDash(series.dash || []);
    ctx.beginPath();
    neuromodHistory.forEach((sample, index) => {
      const value = sample[series.key];
      let y;
      if (series.scale === "level") y = yLevel(value);
      else if (series.scale === "unit") y = yUnit(value);
      else y = yUnit(energyMax > 0 ? value / energyMax : 0);
      if (index === 0) ctx.moveTo(xAt(index), y);
      else ctx.lineTo(xAt(index), y);
    });
    ctx.stroke();
  });
  ctx.setLineDash([]);
  let x = left;
  ctx.font = "9px sans-serif";
  ctx.textAlign = "left";
  NEUROMOD_SERIES.forEach(series => {
    ctx.fillStyle = series.color;
    ctx.fillText(series.label, x, 11);
    x += ctx.measureText(series.label).width + 8;
  });
  const latest = neuromodHistory[n - 1];
  if (neuromodChipEl) {
    neuromodChipEl.textContent = "DA " + latest.dopamine.toFixed(2) + " · 5-HT " + latest.serotonin.toFixed(2)
      + (latest.atp == null ? "" : " · ATP " + latest.atp.toFixed(2))
      + " · depth " + (latest.depth == null ? "-" : String(latest.depth));
  }
}
function drawScopePanel() {
  if (!scopeCanvas || !scopeCtx) return;
  const rect = preparePanelCanvas(scopeCanvas, scopeCtx);
  if (!rect) return;
  scopeCtx.clearRect(0, 0, rect.width, rect.height);
  scopeCtx.fillStyle = "#171717";
  scopeCtx.fillRect(0, 0, rect.width, rect.height);
  const probes = state.instrumentation.probes.filter(probe => probe.enabled !== false);
  if (probeCountEl) {
    probeCountEl.textContent = String(state.instrumentation.probes.length);
  }
  if (!probes.length) {
    scopeCtx.fillStyle = "#8a8a8a";
    scopeCtx.font = "12px sans-serif";
    scopeCtx.textAlign = "center";
    scopeCtx.fillText("No probes selected", rect.width / 2, rect.height / 2);
    return;
  }
  const left = 12;
  const top = 10;
  const width = rect.width - 24;
  const height = rect.height - 20;
  const laneHeight = height / probes.length;
  let anyScopeEvents = false;
  for (let lane = 0; lane < probes.length; lane += 1) {
    const probe = probes[lane];
    const laneTop = top + lane * laneHeight;
    const laneBottom = laneTop + laneHeight - 6;
    const laneMid = laneBottom - (laneHeight - 16) * 0.5;
    const lowY = laneBottom - 4;
    const highY = laneBottom - (laneHeight - 18);
    scopeCtx.strokeStyle = "rgba(255,255,255,0.08)";
    scopeCtx.lineWidth = 1;
    scopeCtx.beginPath();
    scopeCtx.moveTo(left, laneMid);
    scopeCtx.lineTo(left + width, laneMid);
    scopeCtx.stroke();
    scopeCtx.fillStyle = "#8f8f8f";
    scopeCtx.font = "10px sans-serif";
    scopeCtx.textAlign = "left";
    scopeCtx.fillText(formatGraphTarget(probe), left, laneTop + 9);
    const samples = probe.samples || [];
    if (!samples.length) continue;
    let laneHasEvent = false;
    let prevY = null;
    scopeCtx.strokeStyle = probe.color;
    scopeCtx.lineWidth = 1.5;
    scopeCtx.beginPath();
    samples.forEach((sample, index) => {
      const normalized = Math.max(0, Math.min(1, Number(sample) || 0));
      if (normalized > 0.001) {
        laneHasEvent = true;
      }
      const x = left + index / Math.max(1, PROBE_HISTORY - 1) * width;
      const y = lowY - normalized * (lowY - highY);
      if (index === 0) {
        scopeCtx.moveTo(x, y);
      } else {
        if (prevY !== null) {
          scopeCtx.lineTo(x, prevY);
        }
        scopeCtx.lineTo(x, y);
      }
      prevY = y;
    });
    scopeCtx.stroke();
    if (laneHasEvent) {
      anyScopeEvents = true;
    }
  }
  if (!anyScopeEvents) {
    scopeCtx.fillStyle = "rgba(175,175,175,0.9)";
    scopeCtx.font = "11px sans-serif";
    scopeCtx.textAlign = "center";
    scopeCtx.fillText("No spikes in selected probes", rect.width / 2, rect.height - 8);
  }
}
function drawRasterPanel() {
  if (!rasterCanvas || !rasterCtx) return;
  const rect = preparePanelCanvas(rasterCanvas, rasterCtx);
  if (!rect) return;
  rasterCtx.clearRect(0, 0, rect.width, rect.height);
  rasterCtx.fillStyle = "#171717";
  rasterCtx.fillRect(0, 0, rect.width, rect.height);
  const frames = state.instrumentation.outputRaster || [];
  if (rasterFramesEl) {
    rasterFramesEl.textContent = String(frames.length);
  }
  const outputCount = currentRasterOutputCount();
  if (!frames.length || !outputCount) {
    rasterCtx.fillStyle = "#8a8a8a";
    rasterCtx.font = "12px sans-serif";
    rasterCtx.textAlign = "center";
    rasterCtx.fillText("No output spikes yet", rect.width / 2, rect.height / 2);
    return;
  }
  const left = 8;
  const top = 8;
  const width = rect.width - 16;
  const height = rect.height - 16;
  const cw = width / Math.max(1, frames.length);
  const ch = height / Math.max(1, outputCount);
  rasterCtx.fillStyle = "rgba(255,255,255,0.06)";
  rasterCtx.fillRect(left, top, width, height);
  let rasterSpikeCount = 0;
  frames.forEach((frame, columnIndex) => {
    frame.forEach((value, outputIndex) => {
      if (!value) return;
      rasterSpikeCount += 1;
      const x = left + columnIndex * cw;
      const y = top + (outputCount - outputIndex - 1) * ch;
      rasterCtx.fillStyle = "#9ce67a";
      rasterCtx.fillRect(x, y, Math.max(2, cw - 1), Math.max(2, ch - 1));
    });
  });
  if (rasterSpikeCount > 0) {
    rasterCtx.fillStyle = "rgba(210,210,210,0.9)";
    rasterCtx.font = "10px sans-serif";
    rasterCtx.textAlign = "right";
    rasterCtx.fillText(`spikes ${rasterSpikeCount}`, rect.width - 10, 14);
  }
}
function drawInputRasterPanel() {
  if (!inputRasterCanvas || !inputRasterCtx) return;
  const rect = preparePanelCanvas(inputRasterCanvas, inputRasterCtx);
  if (!rect) return;
  inputRasterCtx.fillStyle = "#171717";
  inputRasterCtx.fillRect(0, 0, rect.width, rect.height);
  const frames = state.instrumentation.inputRaster || [];
  if (inputRasterFramesEl) inputRasterFramesEl.textContent = String(frames.length);
  if (!frames.length) {
    inputRasterCtx.fillStyle = "#8a8a8a";
    inputRasterCtx.font = "12px sans-serif";
    inputRasterCtx.textAlign = "center";
    inputRasterCtx.fillText("No input spikes yet", rect.width / 2, rect.height / 2);
    return;
  }
  const left = 8;
  const top = 8;
  const width = rect.width - 16;
  const height = rect.height - 16;
  const rows = Math.min(MAX_INPUT_RASTER_ROWS,
    Math.max(1, state.instrumentation.inputRasterNeuronCount || currentSensoryCount()));
  const cw = width / Math.max(1, frames.length);
  const ch = height / rows;
  inputRasterCtx.fillStyle = "rgba(255,255,255,0.06)";
  inputRasterCtx.fillRect(left, top, width, height);
  let spikes = 0;
  frames.forEach((frame, column) => {
    spikes += frame.spikeCount;
    frame.rows.forEach(row => {
      inputRasterCtx.fillStyle = "#71e0b1";
      inputRasterCtx.fillRect(left + column * cw, top + (rows - row - 1) * ch,
        Math.max(2, cw - 1), Math.max(2, ch - 1));
    });
  });
  if (spikes > 0) {
    inputRasterCtx.fillStyle = "rgba(210,210,210,0.9)";
    inputRasterCtx.font = "10px sans-serif";
    inputRasterCtx.textAlign = "right";
    inputRasterCtx.fillText(`spikes ${spikes}`, rect.width - 10, 14);
  }
}
function renderProbeList() {
  if (!scopeProbesEl) return;
  const probes = state.instrumentation.probes;
  if (probeCountEl) {
    probeCountEl.textContent = String(probes.length);
  }
  if (!probes.length) {
    scopeProbesEl.innerHTML = '<div class="muted">No probes selected yet.</div>';
    updateProbeHint();
    return;
  }
  scopeProbesEl.innerHTML = probes.map(probe => `<div class="probe-pill${probe.enabled === false ? " off" : ""}">
        <span class="probe-swatch" style="background:${escapeHtml(probe.color)}"></span>
        <button class="probe-toggle" data-probe-toggle="${probe.id}" type="button">${probe.enabled === false ? "Off" : "On"}</button>
        <span class="probe-label">${escapeHtml(probe.label)}</span>
        <button class="probe-remove" data-probe-remove="${probe.id}" type="button">×</button>
      </div>`).join("");
  scopeProbesEl.querySelectorAll("[data-probe-toggle]").forEach(button => {
    button.addEventListener("click", () => {
      const probeId = Number(button.getAttribute("data-probe-toggle"));
      const probe = state.instrumentation.probes.find(item => item.id === probeId);
      if (!probe) return;
      probe.enabled = probe.enabled === false;
      saveInstrumentationState();
      renderInstrumentation();
    });
  });
  scopeProbesEl.querySelectorAll("[data-probe-remove]").forEach(button => {
    button.addEventListener("click", () => {
      const probeId = Number(button.getAttribute("data-probe-remove"));
      state.instrumentation.probes = state.instrumentation.probes.filter(probe => probe.id !== probeId);
      saveInstrumentationState();
      renderInstrumentation();
      setToolStatus("Removed probe.");
    });
  });
  updateProbeHint();
}
function renderInstrumentation() {
  renderEqPanel();
  drawScopePanel();
  drawInputRasterPanel();
  drawRasterPanel();
  renderProbeList();
  syncProbeControls();
}
function addProbe(target) {
  if (!target) return null;
  if (target.targetType === "early") {
    setToolStatus("Spike probes are only supported for sensory/hidden/output neurons.");
    return null;
  }
  const maxIndex = target.targetType === "hidden" ? currentHiddenCount(target.layer) : target.targetType === "output" ? currentOutputCount() : currentSensoryCount();
  if (!maxIndex) {
    setToolStatus("Load an active network snapshot before adding probes.");
    return null;
  }
  if (target.index < 0 || target.index >= maxIndex) {
    setToolStatus(`Probe index ${target.index} is out of range for ${target.targetType}.`);
    return null;
  }
  const existing = findProbeByTarget(target);
  if (existing) {
    existing.enabled = true;
    setToolStatus(`Probe already exists: ${existing.label}`);
    saveInstrumentationState();
    renderInstrumentation();
    return existing;
  }
  const probeId = state.instrumentation.nextProbeId;
  const probe = normalizeProbe({
    id: probeId,
    targetType: target.targetType,
    layer: target.layer,
    index: target.index,
    label: probeDefaultLabel(target.targetType, target.layer || 0, target.index),
    color: PROBE_COLORS[(probeId - 1) % PROBE_COLORS.length],
    enabled: true
  }, probeId);
  state.instrumentation.nextProbeId += 1;
  state.instrumentation.probes.push(probe);
  saveInstrumentationState();
  renderInstrumentation();
  setToolStatus(`Added probe ${probe.label}.`);
  return probe;
}
function updateEqBands(sensoryIndices) {
  const nextBands = Array.from({
    length: EQ_BANDS
  }, () => 0);
  const sensoryCount = Math.max(1, currentSensoryCount(), sensoryIndices.reduce((maxIndex, rawIndex) => Math.max(maxIndex, Number(rawIndex) + 1), 0));
  if (sensoryIndices.length) {
    sensoryIndices.forEach(rawIndex => {
      const index = Number(rawIndex);
      if (!Number.isFinite(index) || index < 0) return;
      const band = Math.max(0, Math.min(EQ_BANDS - 1, Math.floor(index / sensoryCount * EQ_BANDS)));
      nextBands[band] += 1;
    });
    const denom = Math.max(1, sensoryIndices.length);
    for (let i = 0; i < nextBands.length; i += 1) {
      nextBands[i] = Math.min(1, nextBands[i] / denom);
    }
  }
  state.instrumentation.eqBands = state.instrumentation.eqBands.map((previous, index) => {
    const target = nextBands[index] || 0;
    if (!sensoryIndices.length) {
      return previous * 0.95;
    }
    return previous * 0.72 + target * 0.28;
  });
}
function pushInputRasterFrame(sensoryIndices, step = null) {
  const indices = Array.isArray(sensoryIndices) ? sensoryIndices : [];
  const inferredCount = indices.reduce((count, raw) => {
    const index = Number(raw);
    return Number.isInteger(index) && index >= 0 ? Math.max(count, index + 1) : count;
  }, 0);
  const neuronCount = Math.max(currentSensoryCount(), inferredCount);
  if (!neuronCount) return false;
  if (state.instrumentation.inputRasterNeuronCount !== neuronCount) {
    state.instrumentation.inputRaster = [];
    state.instrumentation.lastInputRasterStep = null;
    state.instrumentation.inputRasterNeuronCount = neuronCount;
  }
  const numericStep = Number(step);
  const hasStep = step !== null && step !== undefined && Number.isFinite(numericStep) && numericStep >= 0;
  if (hasStep) {
    const last = state.instrumentation.lastInputRasterStep;
    if (last !== null && last !== undefined && numericStep < last && last - numericStep > RASTER_HISTORY * 4) {
      state.instrumentation.inputRaster = [];
      state.instrumentation.lastInputRasterStep = null;
    } else if (last !== null && last !== undefined && numericStep <= last) {
      return false;
    }
  }
  const rowCount = Math.min(MAX_INPUT_RASTER_ROWS, neuronCount);
  const rows = new Set();
  let spikeCount = 0;
  indices.forEach(raw => {
    const index = Number(raw);
    if (Number.isInteger(index) && index >= 0 && index < neuronCount) {
      spikeCount += 1;
      rows.add(Math.min(rowCount - 1, Math.floor(index * rowCount / neuronCount)));
    }
  });
  state.instrumentation.inputRaster.push({ rows: Array.from(rows), spikeCount });
  while (state.instrumentation.inputRaster.length > RASTER_HISTORY) {
    state.instrumentation.inputRaster.shift();
  }
  if (hasStep) state.instrumentation.lastInputRasterStep = Math.trunc(numericStep);
  return true;
}
function pushOutputRasterFrame(outputIndices, step = null) {
  const numericStep = Number(step);
  const hasStep = Number.isFinite(numericStep) && numericStep >= 0;
  if (hasStep) {
    const nextStep = Math.trunc(numericStep);
    const rawLastStep = state.instrumentation.lastRasterStep;
    const hasLastStep = rawLastStep !== null && rawLastStep !== undefined;
    const lastStep = Number(rawLastStep);
    if (hasLastStep && Number.isFinite(lastStep) && nextStep < lastStep && lastStep - nextStep > RASTER_HISTORY * 4) {
      state.instrumentation.lastRasterStep = null;
    } else if (hasLastStep && Number.isFinite(lastStep) && nextStep <= lastStep) {
      return false;
    }
  }
  const inferredFromIndices = outputIndices.reduce((maxCount, rawIndex) => {
    const index = Number(rawIndex);
    if (!Number.isFinite(index) || index < 0) return maxCount;
    return Math.max(maxCount, Math.trunc(index) + 1);
  }, 0);
  const existingFrames = state.instrumentation.outputRaster || [];
  const existingCount = currentRasterOutputCount();
  const outputCount = Math.min(
    MAX_RASTER_OUTPUTS,
    existingFrames.length
      ? Math.max(existingCount, inferredFromIndices)
      : (inferredFromIndices || existingCount)
  );
  if (!outputCount) return false;
  state.instrumentation.outputRaster = existingFrames.map(existing => {
    if (!Array.isArray(existing)) {
      return Array.from({
        length: outputCount
      }, () => 0);
    }
    if (existing.length === outputCount) {
      return existing;
    }
    if (existing.length > outputCount) {
      return existing.slice(0, outputCount);
    }
    const padded = existing.slice();
    while (padded.length < outputCount) {
      padded.push(0);
    }
    return padded;
  });
  const frame = Array.from({
    length: outputCount
  }, () => 0);
  outputIndices.forEach(rawIndex => {
    const index = Number(rawIndex);
    if (Number.isFinite(index) && index >= 0 && index < outputCount) {
      frame[index] = 1;
    }
  });
  state.instrumentation.outputRaster.push(frame);
  while (state.instrumentation.outputRaster.length > RASTER_HISTORY) {
    state.instrumentation.outputRaster.shift();
  }
  if (hasStep) {
    state.instrumentation.lastRasterStep = Math.trunc(numericStep);
  }
  return true;
}
function readProbeValue(probe, sensorySet, hiddenSets, outputSet) {
  if (probe.targetType === "hidden") {
    return hiddenSets[probe.layer] && hiddenSets[probe.layer].has(probe.index) ? 1 : 0;
  }
  if (probe.targetType === "output") {
    return outputSet.has(probe.index) ? 1 : 0;
  }
  return sensorySet.has(probe.index) ? 1 : 0;
}
function pushProbeSamples(activity) {
  var _activity$sensory, _activity$output;
  const sensorySet = new Set(((activity === null || activity === void 0 || (_activity$sensory = activity.sensory) === null || _activity$sensory === void 0 ? void 0 : _activity$sensory.indices) || []).map(index => Number(index)));
  const hiddenSets = Array.isArray(activity === null || activity === void 0 ? void 0 : activity.hidden) ? activity.hidden.map(layer => new Set(((layer === null || layer === void 0 ? void 0 : layer.indices) || []).map(index => Number(index)))) : [];
  const outputSet = new Set(((activity === null || activity === void 0 || (_activity$output = activity.output) === null || _activity$output === void 0 ? void 0 : _activity$output.indices) || []).map(index => Number(index)));
  state.instrumentation.probes.forEach(probe => {
    const spike = readProbeValue(probe, sensorySet, hiddenSets, outputSet) > 0 ? 1 : 0;
    if (spike) {
      probe.scopeLevel = 1;
      probe.holdSamples = PROBE_HOLD_SAMPLES;
    } else if ((probe.holdSamples || 0) > 0) {
      probe.holdSamples = Math.max(0, (probe.holdSamples || 0) - 1);
    } else {
      probe.scopeLevel = Math.max(0, Number(probe.scopeLevel || 0) - PROBE_RELEASE_STEP);
    }
    const sample = Number(probe.scopeLevel || 0);
    probe.samples.push(sample > 0.0001 ? sample : 0);
    while (probe.samples.length > PROBE_HISTORY) {
      probe.samples.shift();
    }
  });
}
function pushInstrumentationFrame(activity) {
  var _activity$sensory2, _activity$output2;
  const sensoryIndices = (activity === null || activity === void 0 || (_activity$sensory2 = activity.sensory) === null || _activity$sensory2 === void 0 ? void 0 : _activity$sensory2.indices) || [];
  const outputIndices = (activity === null || activity === void 0 || (_activity$output2 = activity.output) === null || _activity$output2 === void 0 ? void 0 : _activity$output2.indices) || [];
  updateEqBands(sensoryIndices);
  const sensoryHistory = Array.isArray(activity === null || activity === void 0 ? void 0 : activity.sensory_history) ? activity.sensory_history.slice() : [];
  sensoryHistory.sort((a, b) => Number(a && a.step) - Number(b && b.step));
  sensoryHistory.forEach(frame => {
    if (frame && frame.step != null) pushInputRasterFrame(frame.indices, frame.step);
  });
  const outputHistory = Array.isArray(activity === null || activity === void 0 ? void 0 : activity.output_history) ? activity.output_history.slice() : [];
  if (outputHistory.length) {
    const ordered = outputHistory.sort((a, b) => {
      const as = Number(a && a.step);
      const bs = Number(b && b.step);
      if (Number.isFinite(as) && Number.isFinite(bs)) return as - bs;
      if (Number.isFinite(as)) return -1;
      if (Number.isFinite(bs)) return 1;
      return 0;
    });
    let appended = 0;
    ordered.forEach(frame => {
      const indices = Array.isArray(frame === null || frame === void 0 ? void 0 : frame.indices) ? frame.indices : [];
      const didAppend = pushOutputRasterFrame(indices, frame === null || frame === void 0 ? void 0 : frame.step);
      if (didAppend) {
        appended += 1;
        pushProbeSamples({
          ...(activity || {}),
          output: {
            indices
          }
        });
      }
    });
    if (!appended) {
      renderInstrumentation();
      return;
    }
  } else {
    const didAppend = pushOutputRasterFrame(outputIndices, activity === null || activity === void 0 ? void 0 : activity.sim_step);
    if (didAppend || !(activity !== null && activity !== void 0 && activity.sim_step != null)) {
      pushProbeSamples(activity || {});
    }
  }
  renderInstrumentation();
}
function findNearestGraphNode(clientX, clientY) {
  if (!canvas || !state.instrumentation.screenNodes.length) return null;
  const rect = canvas.getBoundingClientRect();
  const x = clientX - rect.left;
  const y = clientY - rect.top;
  let best = null;
  let bestDist = Infinity;
  state.instrumentation.screenNodes.forEach(node => {
    const dx = node.x - x;
    const dy = node.y - y;
    const dist = Math.sqrt(dx * dx + dy * dy);
    if (dist < bestDist) {
      best = node;
      bestDist = dist;
    }
  });
  return bestDist <= 14 ? best : null;
}
function hideGraphContextMenu() {
  if (graphContextMenu) {
    graphContextMenu.classList.add("hidden");
  }
  state.instrumentation.contextTarget = null;
}
function showGraphContextMenu(target, clientX, clientY) {
  if (!graphContextMenu || !graphContextTitle || !graphContextDetails || !graphAddProbeBtn) return;
  state.instrumentation.contextTarget = target;
  graphContextTitle.textContent = formatGraphTarget(target);
  if (target.targetType === "early") {
    const phase = typeof target.phase === "string" ? target.phase : "specification";
    const progress = Math.round(Math.max(0, Math.min(1, Number(target.progress || 0))) * 100);
    const fromLayer = Number.isFinite(target.sourceLayer) ? target.sourceLayer + 1 : 1;
    const fromParent = Number.isFinite(target.sourceParent) ? target.sourceParent : 0;
    const toLayer = Number.isFinite(target.targetLayer) ? target.targetLayer + 1 : 1;
    const typeName = typeof target.targetTypeName === "string" && target.targetTypeName ? target.targetTypeName : "unassigned";
    const region = typeof target.regionName === "string" && target.regionName ? `, region ${target.regionName}` : "";
    graphContextDetails.textContent = `Early cell ${target.index}: ${phase} ${progress}% | xyz (${target.ex.toFixed(2)}, ${target.ey.toFixed(2)}, ${target.ez.toFixed(2)}) -> (${target.tx.toFixed(2)}, ${target.ty.toFixed(2)}, ${target.tz.toFixed(2)}) | H${fromLayer}:${fromParent} -> H${toLayer} | type ${typeName}${region}.`;
    graphAddProbeBtn.textContent = "No Probe";
    graphAddProbeBtn.disabled = true;
  } else {
    const existing = findProbeByTarget(target);
    graphContextDetails.textContent = target.targetType === "hidden" ? `Hidden layer ${target.layer + 1}, neuron ${target.index}.` : target.targetType === "output" ? `Output neuron ${target.index}.` : `Sensory neuron ${target.index}.`;
    graphAddProbeBtn.textContent = existing ? "Remove Probe" : "Add Probe";
    graphAddProbeBtn.disabled = false;
  }
  graphContextMenu.style.left = `${Math.max(8, Math.min(window.innerWidth - 240, clientX + 12))}px`;
  graphContextMenu.style.top = `${Math.max(8, Math.min(window.innerHeight - 140, clientY + 12))}px`;
  graphContextMenu.classList.remove("hidden");
}
function downloadTextFile(filename, text) {
  const blob = new Blob([text], {
    type: "application/json;charset=utf-8"
  });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  document.body.appendChild(link);
  link.click();
  link.remove();
  URL.revokeObjectURL(url);
}
function pickJsonFile() {
  return new Promise(resolve => {
    const input = document.createElement("input");
    input.type = "file";
    input.accept = ".json,application/json";
    input.addEventListener("change", async () => {
      const file = input.files && input.files[0];
      if (!file) {
        resolve(null);
        return;
      }
      try {
        const text = await file.text();
        resolve(text);
      } catch (_) {
        resolve(null);
      }
    });
    input.click();
  });
}
async function applyRemoteJsonPayload(raw, label) {
  const payloadKind = label.toLowerCase().includes("snapshot") ? "snapshot" : "config";
  if (isWorkspaceMode()) {
    if (!hasAarnnUseAccess()) {
      setToolStatus(`AARNN use authorisation is required before loading ${label.toLowerCase()}.`);
      return false;
    }
    const workspace = getActiveWorkspaceMeta();
    if (!workspace) {
      setToolStatus(`Select a workspace before loading ${label.toLowerCase()}.`);
      return false;
    }
    const ok = await importWorkspacePayload(raw, payloadKind, {
      replaceBaseline: true
    });
    if (ok) {
      setToolStatus(`${label} applied to workspace ${workspaceBaseLabel(workspace)}.`);
      resetInstrumentationBuffers();
    }
    return ok;
  }
  if (!state.active || !state.activeNetwork) {
    setToolStatus(`Select an active target and network before loading ${label.toLowerCase()}.`);
    return false;
  }
  try {
    const orchestratorAddr = getActiveOrchestratorAddr();
    if (!orchestratorAddr) {
      setToolStatus(`Select an orchestrator before loading ${label.toLowerCase()}.`);
      return false;
    }
    const management = generatedManagementClient();
    if (!management) {
      setToolStatus("Versioned management client is unavailable; update refused.");
      return false;
    }
    const res = await management.updateNetwork({
      addr: orchestratorAddr,
      network_id: state.activeNetwork,
      config_json: raw
    });
    if (!res.ok) {
      const err = await res.json().catch(() => ({}));
      setToolStatus(err.error || `Failed to load ${label.toLowerCase()}.`);
      return false;
    }
    setToolStatus(`${label} applied to ${state.activeNetwork}.`);
    resetInstrumentationBuffers();
    await pollAll();
    await fetchSnapshotForActive();
    return true;
  } catch (_) {
    setToolStatus(`Failed to load ${label.toLowerCase()}.`);
    return false;
  }
}
function currentConfigJson() {
  var _state$snapshot7;
  if ((_state$snapshot7 = state.snapshot) !== null && _state$snapshot7 !== void 0 && _state$snapshot7.net) {
    return JSON.stringify(state.snapshot.net, null, 2);
  }
  const meta = getActiveNetworkMeta();
  if (meta !== null && meta !== void 0 && meta.config_json) {
    try {
      return JSON.stringify(JSON.parse(meta.config_json), null, 2);
    } catch (_) {
      return meta.config_json;
    }
  }
  return "";
}
function currentNetworkJson() {
  return state.snapshot ? JSON.stringify(state.snapshot, null, 2) : "";
}
function normalizeIndicesEnvelope(raw) {
  if (Array.isArray(raw)) {
    return {
      indices: raw.map(index => Number(index)).filter(index => Number.isFinite(index) && index >= 0)
    };
  }
  if (raw && Array.isArray(raw.indices)) {
    return {
      indices: raw.indices.map(index => Number(index)).filter(index => Number.isFinite(index) && index >= 0)
    };
  }
  return {
    indices: []
  };
}
function normalizeActivityPayload(activity) {
  if (!activity || typeof activity !== "object") {
    return {
      sim_step: null,
      sim_time_ms: null,
      sensory: {
        indices: []
      },
      hidden: [],
      output: {
        indices: []
      },
      sensory_history: [],
      output_history: []
    };
  }
  const normalizeHistoryFrame = (frame, fallbackStep) => {
    const envelope = normalizeIndicesEnvelope(frame);
    const stepValue = frame && frame.step != null ? frame.step : fallbackStep;
    const rawStep = stepValue == null ? NaN : Number(stepValue);
    return {
      step: Number.isFinite(rawStep) && rawStep >= 0 ? Math.trunc(rawStep) : null,
      indices: envelope.indices
    };
  };
  const simStep = Number(activity.sim_step);
  const history = Array.isArray(activity.output_history) ? activity.output_history.map((frame, offset) => {
    const fallbackStep = Number.isFinite(simStep) ? simStep - offset : null;
    return normalizeHistoryFrame(frame, fallbackStep);
  }) : [];
  const sensoryHistory = Array.isArray(activity.sensory_history)
    ? activity.sensory_history.map(frame => normalizeHistoryFrame(frame, null)) : [];
  return {
    ...activity,
    sim_step: Number.isFinite(simStep) ? Math.trunc(simStep) : null,
    sim_time_ms: Number.isFinite(Number(activity.sim_time_ms)) ? Number(activity.sim_time_ms) : null,
    sensory: normalizeIndicesEnvelope(activity.sensory),
    hidden: Array.isArray(activity.hidden) ? activity.hidden.map(layer => normalizeIndicesEnvelope(layer)) : [],
    output: normalizeIndicesEnvelope(activity.output),
    sensory_history: sensoryHistory,
    output_history: history
  };
}
function smoothHull(points, iterations = 2) {
  if (!points || points.length < 3) return points || [];
  let current = points;
  for (let iter = 0; iter < iterations; iter++) {
    const next = [];
    for (let i = 0; i < current.length; i++) {
      const p1 = current[i];
      const p2 = current[(i + 1) % current.length];
      next.push({
        x: 0.75 * p1.x + 0.25 * p2.x,
        y: 0.75 * p1.y + 0.25 * p2.y
      });
      next.push({
        x: 0.25 * p1.x + 0.75 * p2.x,
        y: 0.25 * p1.y + 0.75 * p2.y
      });
    }
    current = next;
  }
  return current;
}

// k-NN Concave Hull (Moreira & Santos, simplified)
function concaveHull(points, k) {
  if (!points || points.length < 4) return points || [];
  // Copy
  const pts = points.slice().sort((a, b) => a.x === b.x ? a.y - b.y : a.x - b.x);
  const start = {
    x: pts[0].x,
    y: pts[0].y
  };
  const hull = [start];
  let current = start;
  let prevAngle = 0.0; // radians, pointing to +x
  // Remove start from candidates
  const remaining = pts.slice(1);
  function dist2(a, b) {
    const dx = a.x - b.x,
      dy = a.y - b.y;
    return dx * dx + dy * dy;
  }
  function ang(a, b) {
    return Math.atan2(b.y - a.y, b.x - a.x);
  }
  let guard = 0;
  while (remaining.length && guard++ < 10000) {
    remaining.sort((p, q) => dist2(current, p) - dist2(current, q));
    const neigh = remaining.slice(0, Math.min(k, remaining.length));
    let best = null;
    let bestScore = Infinity;
    for (const p of neigh) {
      const a = ang(current, p);
      let turn = a - prevAngle;
      while (turn <= -Math.PI) turn += 2 * Math.PI;
      while (turn > Math.PI) turn -= 2 * Math.PI;
      const score = turn < 0 ? turn + 2 * Math.PI : turn;
      if (score < bestScore) {
        bestScore = score;
        best = p;
      }
    }
    if (!best) break;
    hull.push(best);
    prevAngle = ang(current, best);
    current = best;
    const idx = remaining.indexOf(best);
    if (idx >= 0) remaining.splice(idx, 1);
    if (Math.abs(current.x - start.x) < 1.0 && Math.abs(current.y - start.y) < 1.0 && hull.length > 3) break;
  }
  return hull;
}
function setPlaceholder() {
  cpuEl.textContent = "0.0%";
  ramEl.textContent = "0 MB";
  tempEl.textContent = "n/a";
  gpuEl.textContent = "Not detected";
  gpuStatusEl.textContent = "Inactive";
  neuronsEl.textContent = "0";
  if (hostNeuronsEl) hostNeuronsEl.textContent = "0";
  depthStatusEl.textContent = "0/0";
  capacityScoreEl.textContent = "0.00";
  gaRunningEl.textContent = "No";
  gaPacingEl.textContent = "No";
  gaRampEl.textContent = "No";
  gaProgressEl.textContent = "-";
  gaBestEl.textContent = "-";
  clusterGaEvalsEl.textContent = "0";
  stepTimeEl.textContent = "0.00 ms";
  activeTargetEl.textContent = "-";
  nodesCountEl.textContent = "0";
  networksCountEl.textContent = "0";
  updateGrowthIoRatio(null);
  setStableSublist(clusterNodesEl, "");
  setStableSublist(clusterNetworksEl, "");
  resetInstrumentationBuffers();
  renderInstrumentation();
}
function rebuildGraph() {
  if (!state.snapshot) {
    state.graph = null;
    drawNetwork();
    return;
  }
  const requestedDisplayKey = state.render.layout === "conventional" ? "synthetic_columns" : "anatomical";
  if (state.snapshot.display_snapshots && !state.snapshot.display_snapshots[requestedDisplayKey]) {
    refreshSnapshotForView();
    return;
  }
  // An anatomical contract is authoritative for anatomical presentation. If
  // its next snapshot is incomplete, retain the last complete graph instead
  // of falling back to live matrix chords from a different projection.
  const anatomicalContract = state.snapshot.display_snapshots && state.snapshot.display_snapshots.anatomical;
  const anatomicalContractIncomplete = state.render.layout === "aarnn" && state.snapshot.display_snapshots &&
    (!anatomicalContract ||
     !Array.isArray(anatomicalContract.nodes) ||
     anatomicalContract.nodes.length === 0 ||
     String(anatomicalContract.provenance || "").toLowerCase() === "unavailable");
  if (anatomicalContractIncomplete) {
    if (state.graph && state.graph.displayContract && String(state.graph.displayContract.mode).toLowerCase() === "anatomical") return;
    state.graph = null;
    drawNetwork();
    return;
  }
  state.graph = buildGraph(state.snapshot, state.render.layout);
  drawNetwork();
}
function formatRatioCount(value) {
  const count = Math.max(0, Math.trunc(Number(value) || 0));
  return count.toLocaleString("en-US");
}
function growthRatioParts(policy) {
  const source = policy && typeof policy === "object" ? policy : {};
  const sensoryNumerator = Math.max(1, Math.trunc(Number(source.sensory_ratio_numerator) || 1));
  const sensoryDenominator = Math.max(1, Math.trunc(Number(source.sensory_ratio_denominator) || Number(source.sensory_per_interneuron) || 1));
  const motorNumerator = Math.max(1, Math.trunc(Number(source.motor_ratio_numerator) || 1));
  const motorDenominator = Math.max(1, Math.trunc(Number(source.motor_ratio_denominator) || Number(source.motor_per_interneuron) || 1));
  return {
    enabled: source.enabled !== false,
    sensoryNumerator,
    sensoryDenominator,
    motorNumerator,
    motorDenominator
  };
}
function growthRatioProfileLabel(net, parts) {
  const design = String((net && net.clumping_design) || "");
  const same = (a, b, c, d) => parts.sensoryNumerator === a && parts.sensoryDenominator === b && parts.motorNumerator === c && parts.motorDenominator === d;
  if (!parts.enabled) return "Disabled";
  if (design === "NematodeWorm" || same(24, 302, 96, 302)) return "C. elegans";
  if (design === "Hexapod" || same(418, 20000, 48, 20000)) return "Drosophila / Hexapod";
  if (design === "ZebraFish" || same(32, 2000, 32, 2000)) return "Zebrafish";
  if (same(1, 8600, 1, 172000)) return "Human CNS / NAO";
  if (design === "None") return "Unknown network average";
  return "Custom ratio policy";
}
function growthRatioText(kind, numerator, denominator) {
  if (numerator === 1) return `1 ${kind} : ${formatRatioCount(denominator)} interneurons`;
  return `${formatRatioCount(numerator)}/${formatRatioCount(denominator)} ${kind} / interneurons (1 ${kind} : ${(denominator / Math.max(1, numerator)).toFixed(2)} interneurons)`;
}
function snapshotMatureInterneuronCount(snapshot) {
  const layers = snapshot && snapshot.topo && Array.isArray(snapshot.topo.layers) ? snapshot.topo.layers : [];
  const topologyCount = layers.reduce((total, layer) => total + (Array.isArray(layer) ? layer.length : 0), 0);
  if (topologyCount > 0) return topologyCount;
  const net = snapshot && snapshot.net ? snapshot.net : {};
  return Math.max(0, Math.trunc(Number(net.num_hidden_layers) || 0)) * Math.max(0, Math.trunc(Number(net.num_hidden_per_layer_initial) || 0));
}
function updateGrowthIoRatio(snapshot) {
  if (!growthIoRatioEl) return;
  if (!snapshot || !snapshot.net) {
    growthIoRatioEl.textContent = "I/O ratio profile: waiting for network snapshot";
    return;
  }
  const net = snapshot.net;
  const parts = growthRatioParts(net.growth_io_ratio_policy);
  const matureInterneurons = snapshotMatureInterneuronCount(snapshot);
  const targetSensory = Math.floor(matureInterneurons * parts.sensoryNumerator / parts.sensoryDenominator);
  const targetMotor = Math.floor(matureInterneurons * parts.motorNumerator / parts.motorDenominator);
  const sensory = Math.max(0, Math.trunc(Number(net.num_sensory_neurons) || 0));
  const motor = Math.max(0, Math.trunc(Number(net.num_output_neurons) || 0));
  const profile = growthRatioProfileLabel(net, parts);
  const population = `mature interneurons: ${formatRatioCount(matureInterneurons)} | sensory: ${formatRatioCount(sensory)} | motor: ${formatRatioCount(motor)} | ratio targets: sensory ${formatRatioCount(targetSensory)} / motor ${formatRatioCount(targetMotor)}`;
  const admission = net.io_channels_are_biological === false
    ? "I/O is mapped external adapter/readout state; biological I/O admission is disabled."
    : "Targets are admitted from mature interneurons; provisional early cells do not form I/O.";
  growthIoRatioEl.innerHTML = `<strong>I/O ratio profile: ${escapeHtml(profile)}</strong><br/>${escapeHtml(growthRatioText("sensory", parts.sensoryNumerator, parts.sensoryDenominator))} · ${escapeHtml(growthRatioText("motor", parts.motorNumerator, parts.motorDenominator))}<br/>${escapeHtml(population)}<br/><small>${escapeHtml(admission)}</small>`;
}
function syncControlsToSnapshot(snapshot) {
  var _net$aarnn_bio$stp_en, _net$aarnn_bio, _net$aarnn_bio$neurom, _net$aarnn_bio2;
  if (!snapshot || !snapshot.net) return;
  const net = snapshot.net;
  const meta = getActiveNetworkMeta();
  if (meta) {
    if (meta.neuron_model && meta.neuron_model !== state.lastModel) {
      state.lastModel = meta.neuron_model;
      updateSegmentedSelector(modelSelector, meta.neuron_model);
    }
    if (meta.learning_rule && meta.learning_rule !== state.lastLearning) {
      state.lastLearning = meta.learning_rule;
      updateSegmentedSelector(learningSelector, meta.learning_rule);
    }
  }
  aarnnRandomness.value = net.aarnn_synaptic_energy_randomness;
  aarnnRandomnessValue.textContent = net.aarnn_synaptic_energy_randomness.toFixed(2);
  const depth = typeof net.aarnn_layer_depth === 'number' ? net.aarnn_layer_depth : 5;
  aarnnDepth.value = depth;
  aarnnDepthValue.textContent = depth;
  useDelays.checked = net.use_aarnn_delays;
  useMorphology.checked = net.use_morphology;
  useStp.checked = (_net$aarnn_bio$stp_en = (_net$aarnn_bio = net.aarnn_bio) === null || _net$aarnn_bio === void 0 ? void 0 : _net$aarnn_bio.stp_enabled) !== null && _net$aarnn_bio$stp_en !== void 0 ? _net$aarnn_bio$stp_en : true;
  useNeuromod.checked = (_net$aarnn_bio$neurom = (_net$aarnn_bio2 = net.aarnn_bio) === null || _net$aarnn_bio2 === void 0 ? void 0 : _net$aarnn_bio2.neuromodulation_enabled) !== null && _net$aarnn_bio$neurom !== void 0 ? _net$aarnn_bio$neurom : true;
  evolution3d.checked = net.growth_enabled;
  growth3dInput.checked = net.growth_enabled; // Assuming they are linked for now
  clumpingDesign.value = net.clumping_design || "HumanBrain";
  updateGrowthIoRatio(snapshot);
}
function updateSegmentedSelector(selector, value) {
  if (!selector) return;
  const buttons = selector.querySelectorAll("button");
  buttons.forEach(btn => {
    const btnValue = btn.dataset.model || btn.dataset.learning;
    if (btnValue === value) {
      btn.classList.add("active");
    } else {
      btn.classList.remove("active");
    }
  });
}
function buildAarnnHumanDefaults() {
  return {
    growth_enabled: true,
    use_morphology: true,
    morpho_growth_enabled: true,
    use_aarnn_delays: true,
    aarnn_layer_depth: 5,
    clumping_design: "HumanBrain",
    aarnn_velocity: 10.0,
    axon_velocity: 20.0,
    dend_velocity: 5.0,
    p_release_default: 0.7,
    bouton_latency_ms: 0.5,
    bouton_jitter_ms: 0.1,
    enforce_unique_geometry: true,
    use_mid_bends: true,
    aarnn_synaptic_energy_randomness: 0.1,
    aarnn_resonance_gain: 0.2,
    aarnn_resonance_decay: 0.1,
    aarnn_neuromod_baseline_dopamine: 1.0,
    aarnn_neuromod_baseline_ach: 1.0,
    aarnn_neuromod_baseline_serotonin: 1.0,
    aarnn_neuromod_dopamine_signal: "perceptual_error",
    aarnn_neuromod_ach_signal: "sensory_spikes",
    aarnn_neuromod_serotonin_signal: "stability",
    aarnn_reward_proxy: 0.0,
    aarnn_neuromod_decay: 0.05,
    aarnn_neuromod_error_gain: 0.0,
    aarnn_neuromod_activity_gain: 0.0,
    aarnn_neuromod_stability_gain: 0.0,
    aarnn_inhibitory_fraction: 0.2,
    aarnn_dale_strictness: 0.75,
    aarnn_gap_junction_strength: 0.02,
    aarnn_nmda_voltage_sensitivity: 0.04,
    aarnn_triplet_ltp_gain: 0.25,
    aarnn_triplet_ltd_gain: 0.15,
    aarnn_synaptic_scaling_strength: 0.02,
    aarnn_synaptic_scaling_target: 1.0,
    aarnn_distance_attenuation_per_unit: 0.15,
    aarnn_release_prob_heterogeneity: 0.1,
    aarnn_bio: {
      stp_enabled: true,
      neuromodulation_enabled: true
    }
  };
}
async function updateNetworkSettings(options = {}) {
  var _modelSelector$queryS2, _learningSelector$que2, _state$snapshot8;
  if (!activeSource()) return;
  if (isWorkspaceMode() && !hasAarnnUseAccess()) {
    setToolStatus("AARNN use authorisation is required to update workspace settings.");
    return;
  }
  const forceBaseline = options.forceBaseline === true;
  const activeModel = (_modelSelector$queryS2 = modelSelector.querySelector("button.active")) === null || _modelSelector$queryS2 === void 0 ? void 0 : _modelSelector$queryS2.dataset.model;
  const activeLearning = (_learningSelector$que2 = learningSelector.querySelector("button.active")) === null || _learningSelector$que2 === void 0 ? void 0 : _learningSelector$que2.dataset.learning;

  // Clone current config if possible, or start with AARNN human-brain defaults.
  const config = !forceBaseline && (_state$snapshot8 = state.snapshot) !== null && _state$snapshot8 !== void 0 && _state$snapshot8.net ? {
    ...state.snapshot.net
  } : buildAarnnHumanDefaults();
  config.aarnn_synaptic_energy_randomness = parseFloat(aarnnRandomness.value);
  config.aarnn_layer_depth = parseInt(aarnnDepth.value);
  config.use_aarnn_delays = useDelays.checked;
  config.use_morphology = useMorphology.checked;
  if (!config.aarnn_bio) config.aarnn_bio = {};
  config.aarnn_bio.stp_enabled = useStp.checked;
  config.aarnn_bio.neuromodulation_enabled = useNeuromod.checked;
  config.growth_enabled = evolution3d.checked;
  config.clumping_design = clumpingDesign.value;
  const configJson = JSON.stringify(config);
  if (isWorkspaceMode()) {
    await importWorkspacePayload(configJson, "config", {
      replaceBaseline: true,
      neuron_model: activeModel,
      learning_rule: activeLearning
    });
    return;
  }
  const payload = {
    addr: getActiveOrchestratorAddr(),
    network_id: state.activeNetwork,
    config_json: configJson,
    neuron_model: activeModel,
    learning_rule: activeLearning
  };
  if (!payload.addr) {
    console.error("No active orchestrator selected for network update");
    return;
  }
  try {
    const management = generatedManagementClient();
    if (!management) {
      console.error("Versioned management client unavailable; update refused");
      return;
    }
    const res = await management.updateNetwork(payload);
    if (res.ok) {
      console.log("Network settings updated successfully");
    } else {
      console.error("Failed to update network settings");
    }
  } catch (e) {
    console.error("Error updating network settings:", e);
  }
}
async function sendControlAction(action) {
  if (isWorkspaceMode()) {
    const ok = await controlWorkspaceAction(action);
    if (ok) {
      if (action === "start" || action === "repeat") {
        setActiveNetworkPlaying(true);
      } else if (action === "stop" || action === "reset" || action === "new") {
        setActiveNetworkPlaying(false);
      }
    }
    return;
  }
  if (!state.active || !state.activeNetwork) return;
  const orchestratorAddr = getActiveOrchestratorAddr();
  if (!orchestratorAddr) return;
  const payload = {
    addr: orchestratorAddr,
    network_id: state.activeNetwork,
    action
  };
  try {
    const management = generatedManagementClient();
    if (!management) {
      console.error("Versioned management client unavailable; control refused");
      return;
    }
    const res = await management.controlNetwork(payload);
    if (res.ok) {
      if (action === "start" || action === "repeat") {
        setActiveNetworkPlaying(true);
      } else if (action === "stop" || action === "reset" || action === "new") {
        setActiveNetworkPlaying(false);
      }
      await pollAll();
      fetchSnapshotForActive();
    } else {
      console.error("Failed to send control action");
    }
  } catch (e) {
    console.error("Error sending control action:", e);
  }
}
async function initTargets() {
  if (!clusterModeAllowed()) {
    resetTargetsUi();
    state.statusByTarget.clear();
    state.networksByTarget.clear();
    state.active = "";
    state.activeNetwork = "";
    state.activeNodeId = "";
    renderWorkspaceSidebar();
    refreshNetworkSelect();
    return;
  }
  const defaultAddr = await bootstrapDefaultTarget();
  if (state.targets.length === 0) {
    if (isWorkspaceMode()) {
      renderWorkspaceSidebar();
      refreshNetworkSelect();
    } else {
      setPlaceholder();
    }
    return;
  }
  state.targets.forEach(addr => ensureCard(addr));
  if (!state.active || !state.targets.includes(state.active)) {
    setActive(defaultAddr || state.targets[0]);
  } else {
    setActive(state.active);
  }
  await pollAll();
  const activeScore = statusHealthScore(state.statusByTarget.get(state.active));
  const defaultScore = statusHealthScore(state.statusByTarget.get(defaultAddr));
  if (defaultAddr && state.active !== defaultAddr && defaultScore > activeScore) {
    setActive(defaultAddr);
    await pollAll();
    return;
  }
  if (activeScore === 0) {
    let bestTarget = "";
    let bestScore = 0;
    state.targets.forEach(addr => {
      const score = statusHealthScore(state.statusByTarget.get(addr));
      if (score > bestScore) {
        bestScore = score;
        bestTarget = addr;
      }
    });
    if (bestTarget && bestTarget !== state.active) {
      setActive(bestTarget);
      await pollAll();
    }
  }
}
function formatBytes(bytes) {
  if (!bytes) return "0";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  return `${value.toFixed(1)}${units[idx]}`;
}
function escapeHtml(str) {
  return str.replace(/[&<>"']/g, c => {
    switch (c) {
      case "&":
        return "&amp;";
      case "<":
        return "&lt;";
      case ">":
        return "&gt;";
      case '"':
        return "&quot;";
      case "'":
        return "&#39;";
      default:
        return c;
    }
  });
}
const STABLE_PANEL_BLANK = "\u00A0";
function setStablePanelLine(el, message, fallback = STABLE_PANEL_BLANK) {
  if (!el) return;
  const text = typeof message === "string" ? message : "";
  const normalized = text.trim().length ? text : fallback;
  el.textContent = normalized;
  if (normalized === fallback) {
    el.removeAttribute("title");
  } else {
    el.title = text;
  }
}
function setStableSublist(el, htmlRows, placeholder = STABLE_PANEL_BLANK) {
  if (!el) return;
  const rows = typeof htmlRows === "string" ? htmlRows.trim() : "";
  if (rows.length > 0) {
    el.innerHTML = rows;
    return;
  }
  el.innerHTML = `<div class="line line-placeholder">${escapeHtml(placeholder)}</div>`;
}
function syncRenderControls() {
  fullTopologyToggle.checked = state.render.fullTopology;
  edgeLimitInput.value = state.render.edgeLimit;
  edgeLimitValue.textContent = state.render.edgeLimit.toString();
  weightThresholdInput.value = state.render.weightThreshold.toFixed(2);
  weightThresholdValue.textContent = state.render.weightThreshold.toFixed(2);
  updateLayoutButtons();
  syncVisualizationControls();
  updateNetworkViewLayout();
  showRegionLabelsInput.checked = state.render.showRegionLabels;
}
function setIoStatus(text, cssClass = "io-status-idle") {
  state.io.status = text;
  state.io.statusClass = cssClass;
  if (!ioSourceStatus) return;
  ioSourceStatus.textContent = text;
  ioSourceStatus.classList.remove("io-status-idle", "io-status-connecting", "io-status-active", "io-status-error");
  ioSourceStatus.classList.add(cssClass);
}
function setIoPeripheralIndicator(text) {
  if (ioPeripheralIndicator) ioPeripheralIndicator.textContent = text;
}
async function createPeripheralInputSession(brainId) {
  const response = await runtimeFetch("/api/peripheral/sessions", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ brain_id: brainId, local_consent: true, ttl_secs: 300 })
  });
  const payload = await response.json().catch(() => ({}));
  if (!response.ok) {
    throw new Error(payload.error || `Peripheral grant request failed (${response.status})`);
  }
  if (typeof payload.session_id !== "string" || !payload.session_id) {
    throw new Error("Peripheral gateway returned no session identifier");
  }
  return payload;
}
function revokePeripheralInputSession() {
  const sessionId = ioPeripheralSessionId;
  ioPeripheralSessionId = null;
  if (!sessionId) return;
  setIoPeripheralIndicator("Revoking local AER input consent…");
  runtimeFetch("/api/peripheral/sessions", {
    method: "DELETE",
    headers: { "x-aarnn-peripheral-session": sessionId },
    keepalive: true
  }).then(response => {
    if (!response.ok) throw new Error(`revoke failed (${response.status})`);
    setIoPeripheralIndicator("AER input consent revoked; no peripheral session is active.");
  }).catch(() => {
    setIoPeripheralIndicator("Local AER input stopped. The server session will expire within five minutes.");
  });
}
function syncIoControls() {
  if (!ioInputSource || !ioInputUrl || !ioAerBase || !ioSourceToggle) return;
  state.io.sourceType = normalizeIoSourceType(state.io.sourceType);
  ioInputSource.value = state.io.sourceType;
  ioInputUrl.value = state.io.sourceUrl || "";
  ioAerBase.value = Number.isFinite(Number(state.io.aerBase)) ? Number(state.io.aerBase) : 0;
  const sourceEnabled = ioInputSource.value === "aer-http-stream";
  const videoEnabled = ioInputSource.value === "video-file" || ioInputSource.value === "camera";
  ioInputUrl.disabled = !sourceEnabled || state.io.streaming;
  ioAerBase.disabled = !sourceEnabled || state.io.streaming;
  ioSourceToggle.disabled = !sourceEnabled || ioPeripheralSessionOpening;
  ioSourceToggle.textContent = state.io.streaming ? "Disconnect and revoke" : "Connect with consent";
  if (ioVideoControls) ioVideoControls.hidden = !videoEnabled;
  if (ioVideoAudioControls) ioVideoAudioControls.hidden = !videoEnabled;
  if (ioVideoAudio) ioVideoAudio.checked = Boolean(state.io.videoAudioEnabled);
  updateMediaDeviceOptions();
  const hasVideo = Boolean(ioVideoPreview && (ioVideoPreview.src || state.io.videoStream));
  if (ioVideoPreviewRow) ioVideoPreviewRow.hidden = !videoEnabled || !hasVideo;
  if (ioVideoFilePick) ioVideoFilePick.disabled = ioInputSource.value !== "video-file";
  if (ioCameraToggle) {
    ioCameraToggle.disabled = ioInputSource.value !== "camera";
    ioCameraToggle.textContent = state.io.videoStream ? "Stop camera" : "Start camera";
  }
  if (ioVideoPopout) ioVideoPopout.disabled = !videoEnabled || !hasVideo;
  if (ioCameraDevice) ioCameraDevice.disabled = ioInputSource.value !== "camera" || Boolean(state.io.videoStream);
  if (ioAudioDevice) ioAudioDevice.disabled = !videoEnabled || Boolean(state.io.videoStream);
  if (!state.io.status) {
    setIoStatus("Disconnected", "io-status-idle");
  } else if (ioSourceStatus) {
    setIoStatus(state.io.status, state.io.statusClass || "io-status-idle");
  }
}
function normalizeAerStreamFrame(line) {
  const trimmed = line.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("{")) {
    return JSON.parse(trimmed);
  }
  return {
    aer_payload_hex: trimmed
  };
}
async function sendAerFrameToApi(frame, ctxDefaults) {
  const payload = {
    addr: ctxDefaults.addr,
    network_id: typeof frame.network_id === "string" && frame.network_id ? frame.network_id : ctxDefaults.networkId,
    aer_base: frame.aer_base !== undefined && frame.aer_base !== null ? Number(frame.aer_base) : Number(state.io.aerBase || 0)
  };
  if (typeof frame.node_id === "string" && frame.node_id) {
    payload.node_id = frame.node_id;
  }
  if (typeof frame.step_index === "number" && Number.isFinite(frame.step_index)) {
    payload.step_index = Math.trunc(frame.step_index);
  }
  if (typeof frame.is_backward === "boolean") {
    payload.is_backward = frame.is_backward;
  }
  if (typeof frame.aer_payload_hex === "string" && frame.aer_payload_hex.trim()) {
    payload.aer_payload_hex = frame.aer_payload_hex.trim();
  }
  if (Array.isArray(frame.spike_indices)) {
    payload.spike_indices = frame.spike_indices.map(v => Number(v)).filter(v => Number.isFinite(v) && v >= 0).map(v => Math.trunc(v));
  }
  if (!payload.aer_payload_hex && (!payload.spike_indices || payload.spike_indices.length === 0)) {
    return;
  }
  if (!ioPeripheralSessionId) {
    throw new Error("AER input is not active; connect again to grant a local session");
  }
  const management = generatedManagementClient();
  if (!management) {
    throw new Error("Versioned management client unavailable; AER admission refused");
  }
  const resp = await runtimeFetch("/api/aer/inject", {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "x-aarnn-peripheral-session": ioPeripheralSessionId
    },
    body: JSON.stringify(payload)
  });
  if (!resp.ok) {
    let message = `AER inject failed (${resp.status})`;
    try {
      const err = await resp.json();
      if (err && err.error) {
        message = err.error;
      }
    } catch (_) {}
    throw new Error(message);
  }
}
async function startIoSourceStream() {
  if (state.io.streaming || ioPeripheralSessionOpening) return;
  if (state.io.sourceType !== "aer-http-stream") {
    setIoStatus("Source disabled", "io-status-idle");
    return;
  }
  if (!state.io.sourceUrl) {
    setIoStatus("Enter a source URL", "io-status-error");
    return;
  }
  if (!/^https?:\/\//i.test(state.io.sourceUrl)) {
    setIoStatus("Source URL must start with http:// or https://", "io-status-error");
    return;
  }
  if (!state.active || !state.activeNetwork) {
    setIoStatus("Select active target + network first", "io-status-error");
    return;
  }
  if (!supportsAbortController) {
    setIoStatus("Live source streaming is not supported in this browser.", "io-status-error");
    return;
  }
  ioPeripheralSessionOpening = true;
  syncIoControls();
  setIoStatus("Requesting scoped AER input grant…", "io-status-connecting");
  try {
    const session = await createPeripheralInputSession(state.activeNetwork);
    ioPeripheralSessionId = session.session_id;
    const expiry = new Date(Number(session.expires_at_unix_secs) * 1000).toLocaleTimeString();
    setIoPeripheralIndicator(`Local consent active for AER input to ${state.activeNetwork}; session expires at ${expiry}. Disconnect revokes it immediately.`);
  } catch (error) {
    setIoStatus(`AER input denied: ${error instanceof Error ? error.message : String(error)}`, "io-status-error");
    setIoPeripheralIndicator("No peripheral session is active.");
    ioPeripheralSessionOpening = false;
    syncIoControls();
    return;
  }
  ioPeripheralSessionOpening = false;
  const controller = new AbortController();
  const defaults = {
    addr: state.active,
    networkId: state.activeNetwork
  };
  state.io.streaming = true;
  state.io.connectedAt = Date.now();
  state.io.defaultAddr = defaults.addr;
  state.io.defaultNetworkId = defaults.networkId;
  ioSourceRunner = {
    controller,
    frames: 0
  };
  syncIoControls();
  setIoStatus("Connecting...", "io-status-connecting");
  try {
    const resp = await fetch(state.io.sourceUrl, {
      method: "GET",
      cache: "no-store",
      signal: controller.signal
    });
    if (!resp.ok) {
      throw new Error(`Source request failed (${resp.status})`);
    }
    if (!resp.body) {
      throw new Error("Source returned no stream body");
    }
    setIoStatus(`Streaming -> ${defaults.networkId}@${defaults.addr}`, "io-status-active");
    const reader = resp.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    while (state.io.streaming) {
      const {
        value,
        done
      } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, {
        stream: true
      });
      const lines = buffer.split(/\r?\n/);
      buffer = lines.pop() || "";
      for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed) continue;
        const frame = normalizeAerStreamFrame(trimmed);
        if (!frame) continue;
        await sendAerFrameToApi(frame, defaults);
        if (!ioSourceRunner) break;
        ioSourceRunner.frames += 1;
        if (ioSourceRunner.frames % 20 === 0) {
          setIoStatus(`Streaming ${ioSourceRunner.frames} frames -> ${defaults.networkId}@${defaults.addr}`, "io-status-active");
        }
      }
    }
    if (buffer.trim()) {
      const frame = normalizeAerStreamFrame(buffer.trim());
      if (frame) {
        await sendAerFrameToApi(frame, defaults);
        if (ioSourceRunner) {
          ioSourceRunner.frames += 1;
        }
      }
    }
    if (!controller.signal.aborted) {
      const total = ioSourceRunner ? ioSourceRunner.frames : 0;
      setIoStatus(`Disconnected (source closed, ${total} frames)`, "io-status-idle");
    }
  } catch (error) {
    if (controller.signal.aborted) {
      setIoStatus("Disconnected", "io-status-idle");
    } else {
      setIoStatus(`Source error: ${error instanceof Error ? error.message : String(error)}`, "io-status-error");
    }
  } finally {
    state.io.streaming = false;
    ioSourceRunner = null;
    revokePeripheralInputSession();
    syncIoControls();
  }
}
function stopIoSourceStream() {
  state.io.streaming = false;
  if (ioSourceRunner && ioSourceRunner.controller) {
    ioSourceRunner.controller.abort();
  }
  ioSourceRunner = null;
  revokePeripheralInputSession();
  setIoStatus("Disconnected", "io-status-idle");
  syncIoControls();
}
function closeVideoPopout() {
  if (state.io.videoPopup && !state.io.videoPopup.closed) {
    state.io.videoPopup.close();
  }
  state.io.videoPopup = null;
}
function stopVideoInput() {
  if (state.io.videoStream && state.io.videoStream.getTracks) {
    state.io.videoStream.getTracks().forEach(track => track.stop());
  }
  state.io.videoStream = null;
  state.io.videoHasAudio = false;
  if (ioVideoPreview) {
    ioVideoPreview.pause();
    ioVideoPreview.srcObject = null;
    ioVideoPreview.removeAttribute("src");
    ioVideoPreview.load();
  }
  if (state.io.videoObjectUrl) {
    URL.revokeObjectURL(state.io.videoObjectUrl);
    state.io.videoObjectUrl = "";
  }
  closeVideoPopout();
  syncIoControls();
}
function videoHasAudioTrack(video) {
  return Boolean(
    (video.audioTracks && video.audioTracks.length > 0) ||
    video.mozHasAudio ||
    video.webkitAudioDecodedByteCount > 0
  );
}
function openVideoPopout() {
  if (!ioVideoPreview) return;
  const popup = window.open("", "aarnn-video-preview", "popup=yes,width=760,height=560,resizable=yes");
  if (!popup) {
    setIoStatus("Allow pop-up windows to open the video preview", "io-status-error");
    return;
  }
  popup.document.title = "AARNN video input preview";
  popup.document.body.innerHTML = "<main style=\"margin:0;background:#071018;color:#d8e6ee;font:14px system-ui;padding:12px\"><h1 style=\"font-size:16px\">AARNN video input</h1><video id=\"preview\" controls autoplay muted playsinline style=\"display:block;width:100%;max-height:460px;background:#000\"></video><p>Preview pixels are display state; governed admission remains separately authorised.</p></main>";
  const preview = popup.document.getElementById("preview");
  if (state.io.videoStream) {
    preview.srcObject = state.io.videoStream;
  } else {
    preview.src = ioVideoPreview.src;
  }
  preview.play().catch(() => {});
  state.io.videoPopup = popup;
  setIoStatus("Video preview popped out", "io-status-active");
}
async function startBrowserCamera() {
  if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) {
    setIoStatus("Camera capture is unavailable in this browser", "io-status-error");
    return;
  }
  if (!window.isSecureContext) {
    setIoStatus("Camera capture requires HTTPS or localhost", "io-status-error");
    return;
  }
  try {
    stopVideoInput();
    const video = state.io.cameraDeviceId ? { deviceId: { exact: state.io.cameraDeviceId } } : true;
    const audio = state.io.videoAudioEnabled
      ? (state.io.audioDeviceId ? { deviceId: { exact: state.io.audioDeviceId } } : true)
      : false;
    state.io.videoStream = await navigator.mediaDevices.getUserMedia({ video, audio });
    await refreshMediaDevices();
    ioVideoPreview.srcObject = state.io.videoStream;
    await ioVideoPreview.play();
    setIoStatus(state.io.videoAudioEnabled
      ? "Camera and microphone preview active; Graphic EQ enabled when sensory bands arrive"
      : "Camera preview active; stop is local and immediate", "io-status-active");
    syncIoControls();
  } catch (error) {
    setIoStatus(`Camera permission unavailable: ${error && error.message ? error.message : String(error)}`, "io-status-error");
  }
}
function attachIoControls() {
  if (!ioInputSource || !ioInputUrl || !ioAerBase || !ioSourceToggle) return;
  syncIoControls();
  ioInputSource.addEventListener("change", () => {
    if (state.io.sourceType === "video-file" || state.io.sourceType === "camera") {
      stopVideoInput();
    }
    state.io.sourceType = normalizeIoSourceType(ioInputSource.value);
    if (state.io.sourceType === "none" && state.io.streaming) {
      stopIoSourceStream();
    } else {
      syncIoControls();
    }
    saveIoSettings();
  });
  ioInputUrl.addEventListener("change", () => {
    state.io.sourceUrl = ioInputUrl.value.trim();
    saveIoSettings();
  });
  ioInputUrl.addEventListener("blur", () => {
    state.io.sourceUrl = ioInputUrl.value.trim();
    saveIoSettings();
  });
  ioAerBase.addEventListener("change", () => {
    const v = Number(ioAerBase.value);
    state.io.aerBase = Number.isFinite(v) && v >= 0 ? Math.trunc(v) : 0;
    ioAerBase.value = state.io.aerBase;
    saveIoSettings();
  });
  ioSourceToggle.addEventListener("click", () => {
    if (state.io.streaming) {
      stopIoSourceStream();
    } else {
      startIoSourceStream();
    }
  });
  if (ioVideoFilePick && ioVideoFile) {
    ioVideoFilePick.addEventListener("click", () => ioVideoFile.click());
    ioVideoFile.addEventListener("change", () => {
      const file = ioVideoFile.files && ioVideoFile.files[0];
      if (!file) return;
      stopVideoInput();
      state.io.videoName = file.name;
      state.io.videoObjectUrl = URL.createObjectURL(file);
      ioVideoPreview.src = state.io.videoObjectUrl;
      ioVideoPreview.onloadedmetadata = () => {
        const hasAudio = videoHasAudioTrack(ioVideoPreview);
        if (hasAudio) {
          state.io.videoHasAudio = true;
          if (ioVideoAudioStatus) ioVideoAudioStatus.textContent = "Video audio track detected • Graphic EQ enabled";
          setIoStatus(`Video preview active with audio: ${file.name}`, "io-status-active");
        }
        syncIoControls();
      };
      ioVideoPreview.play().catch(() => {});
      setIoStatus(`Video preview active: ${file.name}`, "io-status-active");
      syncIoControls();
    });
  }
  if (ioCameraToggle) ioCameraToggle.addEventListener("click", () => {
    if (state.io.videoStream) stopVideoInput();
    else startBrowserCamera();
  });
  if (ioCameraDevice) ioCameraDevice.addEventListener("change", () => {
    state.io.cameraDeviceId = ioCameraDevice.value;
    saveIoSettings();
  });
  if (ioAudioDevice) ioAudioDevice.addEventListener("change", () => {
    state.io.audioDeviceId = ioAudioDevice.value;
    saveIoSettings();
  });
  if (ioVideoAudio) ioVideoAudio.addEventListener("change", () => {
    state.io.videoAudioEnabled = ioVideoAudio.checked;
    if (state.io.videoStream) {
      stopVideoInput();
      setIoStatus("Restart camera to apply audio selection", "io-status-idle");
    }
    saveIoSettings();
    syncIoControls();
  });
  if (ioDeviceRefresh) ioDeviceRefresh.addEventListener("click", refreshMediaDevices);
  if (ioVideoPopout) ioVideoPopout.addEventListener("click", openVideoPopout);
  refreshMediaDevices();
}
window.addEventListener("beforeunload", () => {
  if (state.io.streaming) {
    stopIoSourceStream();
  }
  stopVideoInput();
});
function attachControls() {
  syncRenderControls();
  attachIoControls();
  renderInstrumentation();
  syncWorkspaceUi();
  if (workspaceSelect) {
    workspaceSelect.addEventListener("change", async () => {
      state.runtime.activeWorkspace = workspaceSelect.value || "";
      saveActiveWorkspace();
      state.snapshotFailures = 0;
      hideGraphContextMenu();
      resetInstrumentationBuffers();
      state.activity = null;
      refreshNetworkSelect();
      if (state.runtime.activeWorkspace) {
        await loadWorkspaceDetail(state.runtime.activeWorkspace);
        await fetchSnapshotForActive();
        await pollActivity();
        renderWorkspaceSidebar();
      } else {
        await pollAll();
        if (state.active && state.activeNetwork) {
          await fetchSnapshotForActive();
          await pollActivity();
        }
      }
      refreshControlButtons();
    });
  }
  if (workspaceUserInput) {
    workspaceUserInput.addEventListener("change", async () => {
      if (state.authMode !== "none") {
        syncWorkspaceUi();
        return;
      }
      const nextUser = workspaceUserInput.value.trim() || defaultRuntimeUser();
      state.runtime.userId = nextUser;
      saveRuntimeUser();
      state.runtime.workspaces = [];
      state.runtime.details.clear();
      await loadRuntimeStatus();
      refreshNetworkSelect();
      if (isWorkspaceMode()) {
        await fetchSnapshotForActive();
        await pollActivity();
      } else {
        await pollAll();
      }
      setToolStatus(`Runtime sandbox user set to ${nextUser}.`);
    });
  }
  if (workspaceRefreshBtn) {
    workspaceRefreshBtn.addEventListener("click", async () => {
      await loadRuntimeStatus();
      if (isWorkspaceMode()) {
        await fetchSnapshotForActive();
        await pollActivity();
      } else {
        await pollAll();
      }
    });
  }
  if (workspaceCreateBtn) {
    workspaceCreateBtn.addEventListener("click", () => {
      createWorkspaceFromCurrentState();
    });
  }
  if (workspaceDeleteBtn) {
    workspaceDeleteBtn.addEventListener("click", () => {
      deleteSelectedWorkspace();
    });
  }
  if (workspacePullBtn) {
    workspacePullBtn.addEventListener("click", async () => {
      await fetchSnapshotForActive();
      await pollActivity();
      const workspace = getActiveWorkspaceMeta();
      if (workspace) {
        setToolStatus(`Pulled workspace ${workspaceBaseLabel(workspace)}.`);
      }
    });
  }
  if (workspacePushBtn) {
    workspacePushBtn.addEventListener("click", async () => {
      const snapshotJson = currentNetworkJson();
      const configJson = currentConfigJson();
      const payload = snapshotJson || configJson;
      if (!payload) {
        setToolStatus("No snapshot or config is loaded to push.");
        return;
      }
      const kind = snapshotJson ? "snapshot" : "config";
      const ok = await importWorkspacePayload(payload, kind, {
        replaceBaseline: true
      });
      if (ok) {
        const workspace = getActiveWorkspaceMeta();
        if (workspace) {
          setToolStatus(`Pushed ${kind} into workspace ${workspaceBaseLabel(workspace)}.`);
        }
      }
    });
  }
  if (workspaceStartBtn) {
    workspaceStartBtn.addEventListener("click", () => {
      controlWorkspaceAction("start");
    });
  }
  if (workspaceStopBtn) {
    workspaceStopBtn.addEventListener("click", () => {
      controlWorkspaceAction("stop");
    });
  }
  layoutButtons.forEach(btn => {
    btn.addEventListener("click", () => {
      setLayout(btn.dataset.layout);
    });
  });
  fullTopologyToggle.addEventListener("change", () => {
    state.render.fullTopology = fullTopologyToggle.checked;
    saveRenderSettings();
    fetchSnapshotForActive();
  });
  edgeLimitInput.addEventListener("input", () => {
    state.render.edgeLimit = Number(edgeLimitInput.value);
    edgeLimitValue.textContent = edgeLimitInput.value;
  });
  edgeLimitInput.addEventListener("change", () => {
    saveRenderSettings();
    fetchSnapshotForActive();
  });
  weightThresholdInput.addEventListener("input", () => {
    state.render.weightThreshold = Number(weightThresholdInput.value);
    weightThresholdValue.textContent = Number(weightThresholdInput.value).toFixed(2);
  });
  weightThresholdInput.addEventListener("change", () => {
    saveRenderSettings();
    fetchSnapshotForActive();
  });
  showRegionLabelsInput.addEventListener("change", () => {
    state.render.showRegionLabels = showRegionLabelsInput.checked;
    saveRenderSettings();
    drawNetwork();
  });
  if (probeSourceInput) {
    probeSourceInput.addEventListener("change", syncProbeControls);
  }
  if (probeLayerInput) {
    probeLayerInput.addEventListener("input", syncProbeControls);
  }
  if (probeIndexInput) {
    probeIndexInput.addEventListener("input", syncProbeControls);
  }
  if (addProbeBtn) {
    addProbeBtn.addEventListener("click", () => {
      syncProbeControls();
      const targetType = probeSourceInput ? probeSourceInput.value || "sensory" : "sensory";
      const layer = targetType === "hidden" ? Number((probeLayerInput === null || probeLayerInput === void 0 ? void 0 : probeLayerInput.value) || 0) : 0;
      const index = Number((probeIndexInput === null || probeIndexInput === void 0 ? void 0 : probeIndexInput.value) || 0);
      addProbe({
        targetType,
        layer,
        index
      });
    });
  }
  if (clearProbesBtn) {
    clearProbesBtn.addEventListener("click", () => {
      resetInstrumentationBuffers({
        keepProbes: false
      });
      renderInstrumentation();
      setToolStatus("Cleared all probes.");
    });
  }
  if (saveConfigBtn) {
    saveConfigBtn.addEventListener("click", () => {
      const raw = currentConfigJson();
      if (!raw) {
        setToolStatus("No config available to save yet.");
        return;
      }
      downloadTextFile("config.json", raw);
      setToolStatus("Saved current config to config.json.");
    });
  }
  if (loadConfigBtn) {
    loadConfigBtn.addEventListener("click", async () => {
      const raw = await pickJsonFile();
      if (!raw) {
        setToolStatus("No config file selected.");
        return;
      }
      applyRemoteJsonPayload(raw, "Config");
    });
  }
  if (saveNetworkBtn) {
    saveNetworkBtn.addEventListener("click", () => {
      const raw = currentNetworkJson();
      if (!raw) {
        setToolStatus("No snapshot available to save yet.");
        return;
      }
      downloadTextFile("network.json", raw);
      setToolStatus("Saved current network snapshot to network.json.");
    });
  }
  if (loadNetworkBtn) {
    loadNetworkBtn.addEventListener("click", async () => {
      const raw = await pickJsonFile();
      if (!raw) {
        setToolStatus("No network file selected.");
        return;
      }
      applyRemoteJsonPayload(raw, "Network snapshot");
    });
  }
  if (saveProbesBtn) {
    saveProbesBtn.addEventListener("click", () => {
      downloadTextFile("probes.json", JSON.stringify({
        probes: serializeProbes()
      }, null, 2));
      setToolStatus("Saved local probe set to probes.json.");
    });
  }
  if (loadProbesBtn) {
    loadProbesBtn.addEventListener("click", async () => {
      const raw = await pickJsonFile();
      if (!raw) {
        setToolStatus("No probe file selected.");
        return;
      }
      try {
        const parsed = JSON.parse(raw);
        const probes = Array.isArray(parsed) ? parsed : Array.isArray(parsed === null || parsed === void 0 ? void 0 : parsed.probes) ? parsed.probes : null;
        if (!probes) {
          setToolStatus("Probe file must be an array or an object with a probes array.");
          return;
        }
        state.instrumentation.probes = probes.map((probe, idx) => normalizeProbe(probe, idx + 1));
        state.instrumentation.nextProbeId = state.instrumentation.probes.reduce((maxId, probe) => Math.max(maxId, probe.id), 0) + 1;
        state.instrumentation.probes.forEach(probe => {
          probe.samples = [];
        });
        saveInstrumentationState();
        renderInstrumentation();
        setToolStatus("Loaded local probe set.");
      } catch (_) {
        setToolStatus("Probe file is not valid JSON.");
      }
    });
  }
}
function attachCanvasControls() {
  if (!canvas || !supportsCanvas2d) return;
  let dragging = false;
  let lastX = 0;
  let lastY = 0;
  let mode = "pan";
  const startDrag = (clientX, clientY, rotate) => {
    dragging = true;
    lastX = clientX;
    lastY = clientY;
    mode = rotate ? "rotate" : "pan";
    canvas.style.cursor = mode === "pan" ? "grabbing" : "crosshair";
  };
  const stopDrag = () => {
    if (!dragging) return;
    dragging = false;
    canvas.style.cursor = "grab";
  };
  const moveDrag = (clientX, clientY) => {
    if (!dragging) return;
    const dx = clientX - lastX;
    const dy = clientY - lastY;
    lastX = clientX;
    lastY = clientY;
    if (mode === "pan") {
      state.view.offsetX += dx;
      state.view.offsetY += dy;
    } else {
      state.view.rotation += dx * 0.005;
    }
    drawNetwork();
  };
  canvas.addEventListener("contextmenu", e => {
    e.preventDefault();
    const target = findNearestGraphNode(e.clientX, e.clientY);
    if (!target) {
      hideGraphContextMenu();
      return;
    }
    showGraphContextMenu(target, e.clientX, e.clientY);
  });
  canvas.addEventListener("pointerdown", e => {
    hideGraphContextMenu();
    if (e.button === 2) return;
    const allowRotate = state.render.layout !== "conventional";
    startDrag(e.clientX, e.clientY, allowRotate && e.ctrlKey);
    if (typeof canvas.setPointerCapture === "function") {
      canvas.setPointerCapture(e.pointerId);
    }
  });
  canvas.addEventListener("pointerup", e => {
    if (typeof canvas.releasePointerCapture === "function") {
      canvas.releasePointerCapture(e.pointerId);
    }
    stopDrag();
  });
  canvas.addEventListener("pointercancel", () => {
    stopDrag();
  });
  canvas.addEventListener("pointermove", e => {
    moveDrag(e.clientX, e.clientY);
  });
  canvas.addEventListener("wheel", e => {
    e.preventDefault();
    const delta = Math.sign(e.deltaY);
    state.view.zoom = Math.min(2.5, Math.max(0.4, state.view.zoom - delta * 0.05));
    state.visualization.lastStageChangeAt = performance.now();
    drawNetwork();
    refreshSnapshotForView();
  });
  if (typeof window.PointerEvent !== "function") {
    canvas.addEventListener("touchstart", e => {
      if (!e.touches.length) return;
      e.preventDefault();
      const touch = e.touches[0];
      startDrag(touch.clientX, touch.clientY, false);
    }, {
      passive: false
    });
    canvas.addEventListener("touchmove", e => {
      if (!e.touches.length) return;
      e.preventDefault();
      const touch = e.touches[0];
      moveDrag(touch.clientX, touch.clientY);
    }, {
      passive: false
    });
    canvas.addEventListener("touchend", () => {
      stopDrag();
    });
    canvas.addEventListener("touchcancel", () => {
      stopDrag();
    });
  }
  window.addEventListener("resize", refreshSnapshotForView);
}
if (loginForm) {
  loginForm.addEventListener("submit", e => {
    e.preventDefault();
    performLogin(loginUsername.value.trim(), loginPassword.value);
  });
}
if (signupBtn) {
  signupBtn.addEventListener("click", () => {
    performSignup(loginUsername.value.trim(), loginPassword.value);
  });
}
if (logoutBtn) {
  logoutBtn.addEventListener("click", () => {
    performLogout();
  });
}
if (tokenRefreshBtn) {
  tokenRefreshBtn.addEventListener("click", () => {
    loadTokenBalance();
  });
}
if (graphAddProbeBtn) {
  graphAddProbeBtn.addEventListener("click", () => {
    const target = state.instrumentation.contextTarget;
    if (!target) return;
    const existing = findProbeByTarget(target);
    if (existing) {
      state.instrumentation.probes = state.instrumentation.probes.filter(probe => !probeMatches(probe, target));
      saveInstrumentationState();
      renderInstrumentation();
      setToolStatus(`Removed probe ${formatGraphTarget(target)}.`);
    } else {
      addProbe(target);
    }
    hideGraphContextMenu();
  });
}
window.addEventListener("click", event => {
  if (!graphContextMenu || graphContextMenu.classList.contains("hidden")) return;
  if (graphContextMenu.contains(event.target)) return;
  hideGraphContextMenu();
});
async function boot() {
  await initAuth();
  await loadRuntimeStatus();
  syncTokenUi();
  await initTargets();
  resizeCanvas();
  attachControls();
  attachCanvasControls();
  attachPlacementControls();
  renderInstrumentation();
  refreshNetworkSelect();
  if (isWorkspaceMode()) {
    await fetchSnapshotForActive();
    await pollActivity();
  }
}
boot();
if (startStopBtn) {
  startStopBtn.addEventListener("click", () => {
    const action = getActivePlaying() ? "stop" : "start";
    sendControlAction(action);
  });
}
if (repeatBtn) {
  repeatBtn.addEventListener("click", () => sendControlAction("repeat"));
}
if (resetBtn) {
  resetBtn.addEventListener("click", () => sendControlAction("reset"));
}
if (newBtn) {
  newBtn.addEventListener("click", () => sendControlAction("new"));
}
surfaceTabs.forEach(tab => {
  tab.addEventListener("click", () => setSurfaceTab(tab.dataset.surfaceTab || "dashboard"));
});
if (fpvCanvas) fpvCanvas.addEventListener("click", addFpvWaypointFromPointer);
if (document.getElementById("fpv-refresh-projection")) {
  document.getElementById("fpv-refresh-projection").addEventListener("click", loadFpvProjection);
}
if (fpvDetail) {
  fpvDetail.addEventListener("change", () => {
    state.fpv.scene = null;
    state.fpv.sourceKey = "";
    state.fpv.activeNodeIds = [];
    state.fpv.waypoints = [];
    state.fpv.waypointStages = [];
    drawFpvMap();
    loadFpvProjection();
  });
}
if (document.getElementById("fpv-clear-route")) {
  document.getElementById("fpv-clear-route").addEventListener("click", () => {
    state.fpv.waypoints = [];
    state.fpv.waypointStages = [];
    state.fpv.selectedWaypointIndex = -1;
    syncFpvWaypointControls();
    drawFpvMap();
  });
}
if (document.getElementById("fpv-refresh-jobs")) {
  document.getElementById("fpv-refresh-jobs").addEventListener("click", loadFpvJobs);
}
if (fpvSubmitBtn) fpvSubmitBtn.addEventListener("click", submitFpvJob);
if (fpvStageInput) fpvStageInput.addEventListener("input", () => {
  updateSelectedFpvWaypoint({ automatic: false, stage: Math.max(1, Math.min(9, Number(fpvStageInput.value) || 1)) });
});
if (fpvStageAutoInput) fpvStageAutoInput.addEventListener("change", () => {
  state.visualization.lastStageChangeAt = performance.now();
  updateSelectedFpvWaypoint({ automatic: fpvStageAutoInput.checked });
});
if (fpvWaypointSelect) fpvWaypointSelect.addEventListener("change", () => {
  state.fpv.selectedWaypointIndex = Number(fpvWaypointSelect.value);
  syncFpvWaypointControls();
});
if (fpvZoom) fpvZoom.addEventListener("input", () => {
  if (fpvZoomValue) fpvZoomValue.textContent = `${Number(fpvZoom.value).toFixed(1)}×`;
  state.visualization.lastStageChangeAt = performance.now();
  updateSelectedFpvWaypoint({ zoom: Math.max(0.2, Math.min(4, Number(fpvZoom.value) || 1)) });
});
if (visualizationStageInput) visualizationStageInput.addEventListener("input", () => {
  applyVisualizationStage(visualizationStageInput.value, { automatic: false });
});
if (visualizationAutoInput) visualizationAutoInput.addEventListener("change", () => {
  state.render.visualizationAuto = visualizationAutoInput.checked;
  state.visualization.lastStageChangeAt = performance.now();
  saveRenderSettings();
  syncVisualizationControls();
  drawNetwork();
});
if (fpvJobsEl) {
  fpvJobsEl.addEventListener("click", async event => {
    const button = event.target.closest("[data-fpv-action]");
    if (!button) return;
    const jobId = button.dataset.jobId;
    const action = button.dataset.fpvAction;
    if (!jobId || !["cancel", "retry"].includes(action)) return;
    button.disabled = true;
    try {
      const response = await fetch(`/api/fpv/jobs/${encodeURIComponent(jobId)}/${action}`, { method: "POST" });
      const result = await response.json().catch(() => ({}));
      if (!response.ok) throw new Error(result.error || `${action} failed (${response.status})`);
      if (fpvJobFeedback) fpvJobFeedback.textContent = action === "retry" ? `Render ${jobId} queued again.` : `Render ${jobId} cancelled.`;
      await loadFpvJobs();
    } catch (error) {
      if (fpvJobFeedback) fpvJobFeedback.textContent = error && error.message ? error.message : `${action} failed.`;
      button.disabled = false;
    }
  });
}
window.addEventListener("resize", () => {
  if (state.placement.visible) renderPlacement();
  if (state.fpv.visible) drawFpvMap();
});
[modelSelector, learningSelector].forEach(selector => {
  selector.querySelectorAll("button").forEach(btn => {
    btn.addEventListener("click", () => {
      selector.querySelectorAll("button").forEach(b => b.classList.remove("active"));
      btn.classList.add("active");
      updateNetworkSettings();
    });
  });
});
[aarnnRandomness, aarnnDepth].forEach(input => {
  input.addEventListener("input", () => {
    if (input === aarnnRandomness) aarnnRandomnessValue.textContent = parseFloat(input.value).toFixed(2);
    if (input === aarnnDepth) aarnnDepthValue.textContent = input.value;
  });
  input.addEventListener("change", updateNetworkSettings);
});
[useDelays, useMorphology, useStp, useNeuromod, evolution3d, growth3dInput].forEach(input => {
  input.addEventListener("change", e => {
    if (input === evolution3d) growth3dInput.checked = e.target.checked;
    if (input === growth3dInput) evolution3d.checked = e.target.checked;
    updateNetworkSettings();
  });
});
clumpingDesign.addEventListener("change", updateNetworkSettings);
resetBioBtn.addEventListener("click", () => {
  // Biologically plausible defaults matching Rust UI
  updateSegmentedSelector(modelSelector, "aarnn");
  updateSegmentedSelector(learningSelector, "aarnn");
  aarnnRandomness.value = 0.1;
  aarnnRandomnessValue.textContent = "0.10";
  aarnnDepth.value = 5;
  aarnnDepthValue.textContent = "5";
  useDelays.checked = true;
  useMorphology.checked = true;
  useStp.checked = true;
  useNeuromod.checked = true;
  evolution3d.checked = true;
  growth3dInput.checked = true;
  clumpingDesign.value = "HumanBrain";
  updateNetworkSettings({
    forceBaseline: true
  });
});
async function exportModel(format) {
  if (isWorkspaceMode()) {
    if (!hasAarnnObserveAccess()) {
      setToolStatus("AARNN observation authorisation is required to export a workspace.");
      return;
    }
    const workspace = getActiveWorkspaceMeta();
    if (!workspace) return;
    const url = buildWorkspaceApiUrl(workspace, "/export", {
      format
    });
    window.open(url, "_blank");
    return;
  }
  if (!state.active || !state.activeNetwork) return;
  const url = `/api/export?addr=${encodeURIComponent(state.active)}&network_id=${encodeURIComponent(state.activeNetwork)}&format=${format}`;
  window.open(url, '_blank');
}
if (exportNeuromlBtn) exportNeuromlBtn.addEventListener("click", () => exportModel("neuroml"));
if (exportPynnBtn) exportPynnBtn.addEventListener("click", () => exportModel("pynn"));
if (exportNirBtn) exportNirBtn.addEventListener("click", () => exportModel("nir"));
if (exportOnnxBtn) exportOnnxBtn.addEventListener("click", () => exportModel("onnx"));
if (exportTfliteBtn) exportTfliteBtn.addEventListener("click", () => exportModel("tflite"));
if (exportBiox6Btn) exportBiox6Btn.addEventListener("click", () => exportModel("biox6"));
if (previewBiox6Btn) previewBiox6Btn.addEventListener("click", () => exportModel("biox6-preview"));
if (typeof document !== "undefined") {
  document.addEventListener("visibilitychange", () => {
    if (!pageIsVisible()) return;
    scheduleMicrotask(() => {
      loadRuntimeStatus();
      pollAll();
      pollActivity();
      fetchSnapshotForActive();
    });
  });
}
setInterval(() => {
  loadRuntimeStatus();
}, POLL_MS);
setInterval(pollAll, POLL_MS);
setInterval(pollActivity, ACTIVITY_POLL_MS);
setInterval(pollSnapshot, SNAPSHOT_POLL_TICK_MS);
setInterval(() => {
  if (state.fpv.visible && pageIsVisible()) loadFpvJobs();
}, 5000);
