"use strict";

// ============================================================================
// Tauri v2 IPC Helper
// ============================================================================
function invokeCmd(command, args = {}) {
  const invoke = window.__TAURI__?.core?.invoke;
  if (typeof invoke !== "function") {
    return Promise.reject(
      new Error("Tauri IPC bulunamadı (window.__TAURI__.core.invoke eksik).")
    );
  }
  return invoke(command, args);
}

// ============================================================================
// AppConfig Field Definitions (100% verbatim with clutchbox-core/src/config.rs)
// ============================================================================
const CS2_EVENT_FIELDS = [
  { key: "kill", label: "Tekli Kill (Her Kill)" },
  { key: "headshot", label: "Headshot (Kafadan Vuruş)" },
  { key: "double_kill", label: "Double Kill (2K)" },
  { key: "triple_kill", label: "Triple Kill (3K)" },
  { key: "quad_kill", label: "Quad Kill (4K)" },
  { key: "ace", label: "ACE (5K)" },
  { key: "knife_kill", label: "Bıçak Kill" },
  { key: "zeus_kill", label: "Zeus x27 Kill" },
  { key: "sniper_kill", label: "Sniper Kill (AWP / Scout)" },
  { key: "deagle_pistol_kill", label: "Deagle / Tabanca Kill" },
  { key: "grenade_kill", label: "El Bombası / Molotof Kill" },
  { key: "flashed_kill", label: "Körken Kill (Flashed)" },
  { key: "bomb_planted", label: "Bomba Kuruldu" },
  { key: "bomb_defused", label: "Bomba İmha Edildi" },
  { key: "round_mvp", label: "Tur MVP'si" },
  { key: "death", label: "Ölüm" },
];

const LOL_EVENT_FIELDS = [
  { key: "kill", label: "Tekli Kill" },
  { key: "double_kill", label: "Double Kill" },
  { key: "triple_kill", label: "Triple Kill" },
  { key: "quadra_kill", label: "Quadra Kill" },
  { key: "penta_kill", label: "Penta Kill" },
  { key: "first_blood", label: "İlk Kan (First Blood)" },
  { key: "shutdown", label: "Ödül Avı (Shutdown)" },
  { key: "assist", label: "Asist" },
  { key: "death", label: "Ölüm" },
  { key: "ace", label: "Takım Katliamı (ACE)" },
  { key: "dragon_kill", label: "Ejderha Kesimi" },
  { key: "dragon_steal", label: "Ejderha Çalma" },
  { key: "baron_kill", label: "Baron Kesimi" },
  { key: "baron_steal", label: "Baron Çalma" },
  { key: "herald_kill", label: "Vadi Alameti (Herald)" },
  { key: "voidgrubs_kill", label: "Hiçlik Kurtçukları" },
  { key: "turret_kill", label: "Kule Yıkımı" },
  { key: "inhibitor_kill", label: "İnhibitör Yıkımı" },
];

const MIN_TRIM_GAP_SECS = 0.25;

// ============================================================================
// Application State
// ============================================================================
const state = {
  activeTab: "clips",
  systemInfo: {
    ffmpeg_available: false,
    ffmpeg_path: null,
    microphones: [],
    monitors: [],
    cs2_cfg_dir: null,
    cs2_gsi_installed: false,
    media_server_url: "",
  },
  clips: [],
  storageSummary: null,
  filterGame: "all",
  searchQuery: "",
  selectedClipId: null,
  multiSelectMode: false,
  selectedClipIds: new Set(),
  isRenamingTitle: false,

  // Active clip playback & trim
  durationSecs: 0,
  trimStart: 0,
  trimEnd: 0,
  trimPreviewLoop: false,
  playbackRate: 1,
  isExporting: false,
  clipLoadSeq: 0,

  // Web Audio 3-track mixer
  audioCtx: null,
  mixerTracks: [], // { track_index, name, filename, audioEl, sourceNode, gainNode, volumePct, muted }
  fallbackVideoVolumePct: 100,
  fallbackVideoMuted: false,

  // Settings
  savedConfig: null,
  draftConfig: null,
  configPath: "",
  estimatedRamMib: 0,
  settingsDirty: false,
  ramDebounceTimer: null,
};

// ============================================================================
// DOM References
// ============================================================================
const dom = {
  // Topbar
  tabBtns: document.querySelectorAll(".nav-tab"),
  tabPanels: {
    clips: document.getElementById("tab-clips"),
    settings: document.getElementById("tab-settings"),
  },
  clipsCountBadge: document.getElementById("clips-count-badge"),
  ffmpegBadge: document.getElementById("ffmpeg-badge"),
  ffmpegBadgeText: document.getElementById("ffmpeg-badge-text"),
  btnOpenFolder: document.getElementById("btn-open-folder"),
  btnRefresh: document.getElementById("btn-refresh"),

  // Clips Sidebar
  btnToggleMultiselect: document.getElementById("btn-toggle-multiselect"),
  clipSearch: document.getElementById("clip-search-input"),
  filterPills: document.getElementById("game-filter-pills"),
  storageSummaryStrip: document.getElementById("storage-summary-strip"),
  clipsList: document.getElementById("clips-list"),
  bulkActionBar: document.getElementById("bulk-action-bar"),
  bulkSelectedText: document.getElementById("bulk-selected-text"),
  btnBulkSelectAll: document.getElementById("btn-bulk-select-all"),
  btnBulkDelete: document.getElementById("btn-bulk-delete"),
  bulkDeleteConfirmBox: document.getElementById("bulk-delete-confirm-box"),
  bulkDeleteConfirmText: document.getElementById("bulk-delete-confirm-text"),
  btnBulkDeleteConfirm: document.getElementById("btn-bulk-delete-confirm"),
  btnBulkDeleteCancel: document.getElementById("btn-bulk-delete-cancel"),

  // Workspace
  workspaceEmpty: document.getElementById("workspace-empty"),
  workspaceEditor: document.getElementById("workspace-editor"),
  btnActiveFavorite: document.getElementById("btn-active-favorite"),
  activeGameBadge: document.getElementById("active-game-badge"),
  activeTagBadge: document.getElementById("active-tag-badge"),
  activeClipName: document.getElementById("active-clip-name"),
  btnRenameClip: document.getElementById("btn-rename-clip"),
  clipRenameBox: document.getElementById("clip-rename-box"),
  clipRenameInput: document.getElementById("clip-rename-input"),
  btnRenameSave: document.getElementById("btn-rename-save"),
  btnRenameCancel: document.getElementById("btn-rename-cancel"),
  activeClipContextChips: document.getElementById("active-clip-context-chips"),
  activeClipSpecs: document.getElementById("active-clip-specs"),
  activeClipSize: document.getElementById("active-clip-size"),
  activeClipDate: document.getElementById("active-clip-date"),

  // Video & Controls
  player: document.getElementById("player"),
  playerClickOverlay: document.getElementById("player-click-overlay"),
  playerCenterBadge: document.getElementById("player-center-badge"),
  btnPlayPause: document.getElementById("btn-play-pause"),
  iconPlay: document.getElementById("icon-play"),
  iconPause: document.getElementById("icon-pause"),
  playPauseLabel: document.getElementById("play-pause-label"),
  btnNudgeBack: document.getElementById("btn-nudge-back"),
  btnNudgeFwd: document.getElementById("btn-nudge-fwd"),
  currentTimeText: document.getElementById("current-time-text"),
  totalTimeText: document.getElementById("total-time-text"),
  toggleTrimPreview: document.getElementById("toggle-trim-preview"),
  playbackRateSelect: document.getElementById("playback-rate-select"),

  // Timeline & Trim
  scrubTrack: document.getElementById("scrub-track"),
  scrubDimLeft: document.getElementById("scrub-dim-left"),
  scrubTrimBand: document.getElementById("scrub-trim-band"),
  scrubDimRight: document.getElementById("scrub-dim-right"),
  scrubPlayed: document.getElementById("scrub-played"),
  scrubPlayhead: document.getElementById("scrub-playhead"),
  markerPinsLayer: document.getElementById("marker-pins-layer"),
  trimSliderFill: document.getElementById("trim-slider-fill"),
  trimStartRange: document.getElementById("trim-start-range"),
  trimEndRange: document.getElementById("trim-end-range"),
  trimStartDisplay: document.getElementById("trim-start-display"),
  trimDurationDisplay: document.getElementById("trim-duration-display"),
  trimEndDisplay: document.getElementById("trim-end-display"),
  btnSetTrimStart: document.getElementById("btn-set-trim-start"),
  btnSetTrimEnd: document.getElementById("btn-set-trim-end"),
  btnResetTrim: document.getElementById("btn-reset-trim"),
  markerChipsRow: document.getElementById("marker-chips-row"),

  // Mixer & Export
  mixerModeBadge: document.getElementById("mixer-mode-badge"),
  mixerFallbackBanner: document.getElementById("mixer-fallback-banner"),
  mixerFallbackText: document.getElementById("mixer-fallback-text"),
  mixerTracksGrid: document.getElementById("mixer-tracks-grid"),
  exportModeSelect: document.getElementById("export-mode-select"),
  exportModeHint: document.getElementById("export-mode-hint"),
  btnDeleteClip: document.getElementById("btn-delete-clip"),
  deleteConfirmBox: document.getElementById("delete-confirm-box"),
  btnDeleteConfirm: document.getElementById("btn-delete-confirm"),
  btnDeleteCancel: document.getElementById("btn-delete-cancel"),
  btnExportClip: document.getElementById("btn-export-clip"),
  btnExportLabel: document.getElementById("btn-export-label"),

  // Settings
  settingsConfigPath: document.getElementById("settings-config-path"),
  ramEstimatorValue: document.getElementById("ram-estimator-value"),
  footerRamValue: document.getElementById("footer-ram-value"),
  settingsDirtyIndicator: document.getElementById("settings-dirty-indicator"),
  settingsForm: document.getElementById("settings-form"),

  cfgGeneralClipsDir: document.getElementById("cfg-general-clips-dir"),
  cfgGeneralPlaySound: document.getElementById("cfg-general-play-sound"),
  cfgGeneralStartWindows: document.getElementById("cfg-general-start-windows"),

  cfgVideoPreset: document.getElementById("cfg-video-preset"),
  cfgVideoCodec: document.getElementById("cfg-video-codec"),
  cfgVideoBitrate: document.getElementById("cfg-video-bitrate"),
  cfgVideoKeyframe: document.getElementById("cfg-video-keyframe"),
  cfgVideoCaptureMode: document.getElementById("cfg-video-capture-mode"),
  cfgVideoMonitorIndex: document.getElementById("cfg-video-monitor-index"),
  cfgCs2Scaling: document.getElementById("cfg-cs2-scaling"),
  cfgLolScaling: document.getElementById("cfg-lol-scaling"),

  cfgClipPreroll: document.getElementById("cfg-clip-preroll"),
  cfgClipPostroll: document.getElementById("cfg-clip-postroll"),
  cfgClipChain: document.getElementById("cfg-clip-chain"),
  cfgClipMax: document.getElementById("cfg-clip-max"),
  cfgClipManualRange: document.getElementById("cfg-clip-manual-range"),
  cfgClipManual: document.getElementById("cfg-clip-manual"),
  cfgClipHotkey: document.getElementById("cfg-clip-hotkey"),

  cfgAudioGameEnabled: document.getElementById("cfg-audio-game-enabled"),
  cfgAudioCommsEnabled: document.getElementById("cfg-audio-comms-enabled"),
  cfgAudioCommsProcess: document.getElementById("cfg-audio-comms-process"),
  cfgAudioMicEnabled: document.getElementById("cfg-audio-mic-enabled"),
  cfgAudioMicDevice: document.getElementById("cfg-audio-mic-device"),
  cfgAudioBitrate: document.getElementById("cfg-audio-bitrate"),
  cfgHypeEnabled: document.getElementById("cfg-hype-enabled"),
  cfgHypeSensitivity: document.getElementById("cfg-hype-sensitivity"),
  cfgHypeCooldown: document.getElementById("cfg-hype-cooldown"),
  cfgHypeBothChannels: document.getElementById("cfg-hype-both-channels"),

  cfgCs2Enabled: document.getElementById("cfg-cs2-enabled"),
  cfgCs2Port: document.getElementById("cfg-cs2-port"),
  cfgCs2Token: document.getElementById("cfg-cs2-token"),
  cs2GsiStatus: document.getElementById("cs2-gsi-status"),
  btnInstallCs2Gsi: document.getElementById("btn-install-cs2-gsi"),
  cs2CfgDirText: document.getElementById("cs2-cfg-dir-text"),
  cs2EventsGrid: document.getElementById("cs2-events-grid"),

  cfgLolEnabled: document.getElementById("cfg-lol-enabled"),
  cfgLolPoll: document.getElementById("cfg-lol-poll"),
  lolEventsGrid: document.getElementById("lol-events-grid"),

  btnDiscardSettings: document.getElementById("btn-discard-settings"),
  btnSaveSettings: document.getElementById("btn-save-settings"),

  toastContainer: document.getElementById("toast-container"),
};

// ============================================================================
// Formatting & Clip Data Helpers
// ============================================================================
function escapeHtml(str) {
  return String(str ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

function formatTime(secs) {
  if (!Number.isFinite(secs) || secs < 0) secs = 0;
  const mins = Math.floor(secs / 60);
  const rem = secs - mins * 60;
  const whole = Math.floor(rem);
  const tenths = Math.floor((rem - whole) * 10);
  return `${String(mins).padStart(2, "0")}:${String(whole).padStart(2, "0")}.${tenths}`;
}

function formatSizeMb(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0.0 MB";
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function formatBytesCompact(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 MB";
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GB`;
  if (bytes >= 10 * 1024 ** 2) return `${Math.round(bytes / 1024 ** 2)} MB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

function formatDateTr(isoOrMs) {
  if (!isoOrMs) return "—";
  const date = typeof isoOrMs === "number" ? new Date(isoOrMs) : new Date(isoOrMs);
  if (Number.isNaN(date.getTime())) return "—";
  return date.toLocaleString("tr-TR", {
    day: "2-digit",
    month: "short",
    hour: "2-digit",
    minute: "2-digit",
  });
}

function showToast(title, message = "", variant = "info", durationMs = 4500) {
  const el = document.createElement("div");
  el.className = `toast ${variant === "success" ? "toast-success" : variant === "error" ? "toast-error" : ""}`;
  el.innerHTML = `
    <div class="toast-body">
      <div class="toast-title">${escapeHtml(title)}</div>
      ${message ? `<div class="toast-msg">${escapeHtml(message)}</div>` : ""}
    </div>
    <button type="button" class="toast-close" aria-label="Kapat">&times;</button>
  `;
  const closeBtn = el.querySelector(".toast-close");
  const remove = () => {
    if (el.parentNode) el.parentNode.removeChild(el);
  };
  closeBtn.addEventListener("click", remove);
  dom.toastContainer.appendChild(el);
  if (durationMs > 0) {
    setTimeout(remove, durationMs);
  }
}

function getClipMeta(clip) {
  return clip?.metadata || null;
}

function getClipFolderCategory(clip) {
  const rawFolder =
    clip?.folder ||
    clip?.category ||
    (typeof clip?.id === "string" && clip.id.includes("/")
      ? clip.id.split("/")[0]
      : "") ||
    getClipMeta(clip)?.game ||
    clip?.game ||
    "";
  const norm = String(rawFolder).trim().toLowerCase();
  if (norm === "cs2" || norm === "counter-strike 2") return "cs2";
  if (norm === "lol" || norm === "league of legends") return "lol";
  if (norm === "test") return "test";
  if (norm === "exports" || norm === "export") return "exports";
  return norm || "other";
}

function getGameBadgeDisplay(category) {
  switch (category) {
    case "cs2":
      return { text: "CS2", cls: "game-cs2" };
    case "lol":
      return { text: "LoL", cls: "game-lol" };
    case "test":
      return { text: "Test", cls: "game-test" };
    case "exports":
      return { text: "Exports", cls: "game-exports" };
    default:
      return { text: (category || "KLİP").toUpperCase(), cls: "" };
  }
}

function formatPrimaryTag(tag) {
  if (!tag) return "KLİP";
  return String(tag).replace(/_/g, " ").toUpperCase();
}

function getClipFilename(clip) {
  if (clip?.filename) return clip.filename;
  if (typeof clip?.id === "string") {
    const parts = clip.id.split("/");
    return parts[parts.length - 1] || clip.id;
  }
  return "clip.mp4";
}

function getClipDurationSecs(clip) {
  const meta = getClipMeta(clip);
  const ms = meta?.duration_ms ?? clip?.duration_ms;
  if (Number.isFinite(ms) && ms > 0) return ms / 1000;
  if (Number.isFinite(clip?.duration_secs) && clip.duration_secs > 0) return clip.duration_secs;
  return 0;
}

function getClipMarkers(clip) {
  const markers = getClipMeta(clip)?.markers ?? clip?.markers ?? [];
  return Array.isArray(markers) ? markers : [];
}

function getClipPrimaryTag(clip) {
  return getClipMeta(clip)?.primary_tag ?? clip?.primary_tag ?? "";
}

function getClipCreatedAt(clip) {
  return getClipMeta(clip)?.created_at ?? clip?.created_at ?? clip?.modified_at ?? clip?.modified_ms ?? null;
}

function getClipDisplayTitle(clip) {
  const rawTitle = clip?.title ?? getClipMeta(clip)?.title;
  if (typeof rawTitle === "string" && rawTitle.trim()) {
    return rawTitle.trim();
  }
  return getClipFilename(clip);
}

function getClipContextChips(clip) {
  const meta = getClipMeta(clip);
  const mapName = clip?.map_name ?? meta?.map_name ?? null;
  const champion = clip?.champion ?? meta?.champion ?? null;
  const weapons = Array.isArray(clip?.weapons)
    ? clip.weapons
    : Array.isArray(meta?.weapons)
      ? meta.weapons
      : [];
  const matchInfo = clip?.match_info ?? meta?.match_info ?? null;

  const chips = [];
  if (mapName && String(mapName).trim()) {
    chips.push({ kind: "map", text: String(mapName).trim(), title: "Harita" });
  }
  if (champion && String(champion).trim()) {
    chips.push({ kind: "champion", text: String(champion).trim(), title: "Şampiyon" });
  }
  if (weapons.length > 0 && String(weapons[0]).trim()) {
    chips.push({ kind: "weapon", text: String(weapons[0]).trim(), title: "Silah" });
  }
  if (matchInfo && String(matchInfo).trim()) {
    chips.push({ kind: "match", text: String(matchInfo).trim(), title: "Maç / Skor" });
  }
  return chips;
}

function renderContextChipsHtml(clip) {
  return getClipContextChips(clip)
    .map(
      (c) =>
        `<span class="context-chip context-chip-${escapeHtml(c.kind)}" title="${escapeHtml(c.title)}">${escapeHtml(c.text)}</span>`
    )
    .join("");
}

function buildClipMediaUrl(clipId) {
  const base = (state.systemInfo.media_server_url || "").replace(/\/+$/, "");
  const cleanId = String(clipId || "").replace(/^\/+/, "");
  const encodedPath = cleanId.split("/").map(encodeURIComponent).join("/");
  return `${base}/clip/${encodedPath}`;
}

function buildPreviewAudioUrl(filename) {
  const base = (state.systemInfo.media_server_url || "").replace(/\/+$/, "");
  return `${base}/preview/${encodeURIComponent(filename)}`;
}

// ============================================================================
// Tab Navigation & Topbar Actions
// ============================================================================
function switchTab(tabName) {
  state.activeTab = tabName;
  dom.tabBtns.forEach((btn) => {
    const active = btn.dataset.tab === tabName;
    btn.classList.toggle("active", active);
    btn.setAttribute("aria-selected", active ? "true" : "false");
  });
  Object.entries(dom.tabPanels).forEach(([key, panel]) => {
    panel.classList.toggle("active", key === tabName);
  });
}

function renderSystemInfo() {
  const info = state.systemInfo;
  if (info.ffmpeg_available) {
    dom.ffmpegBadge.className = "status-pill status-ok";
    dom.ffmpegBadgeText.textContent = "FFmpeg Hazır";
    dom.ffmpegBadge.title = info.ffmpeg_path ? `FFmpeg: ${info.ffmpeg_path}` : "FFmpeg algılandı";
  } else {
    dom.ffmpegBadge.className = "status-pill status-warn";
    dom.ffmpegBadgeText.textContent = "FFmpeg Bulunamadı";
    dom.ffmpegBadge.title = "Çok kanallı önizleme ve yeniden kodlama için FFmpeg gereklidir.";
  }

  // CS2 GSI info on Settings tab
  if (info.cs2_gsi_installed) {
    dom.cs2GsiStatus.textContent = "GSI Durumu: Kurulu";
    dom.cs2GsiStatus.style.color = "#6ee7b7";
    dom.cs2GsiStatus.style.borderColor = "var(--accent-border)";
  } else {
    dom.cs2GsiStatus.textContent = "GSI Durumu: Kurulu Değil";
    dom.cs2GsiStatus.style.color = "#fcd34d";
    dom.cs2GsiStatus.style.borderColor = "rgba(245, 158, 11, 0.35)";
  }
  dom.cs2CfgDirText.textContent = info.cs2_cfg_dir || "Steam CS2 cfg klasörü henüz tespit edilmedi";

  populateMicrophoneSelect();
  populateMonitorSelect();
}

// ============================================================================
// Clips List, Storage Summary, Multi-Select & Filtering
// ============================================================================
function computeLocalStorageSummary(clips) {
  const summary = {
    total_clips: 0,
    total_bytes: 0,
    favorite_clips: 0,
    by_game: {},
  };
  for (const clip of clips) {
    const size = Number(clip?.size_bytes) || 0;
    summary.total_clips += 1;
    summary.total_bytes += size;
    if (clip?.favorite) summary.favorite_clips += 1;
    const gameKey = clip?.game || getClipFolderCategory(clip) || "other";
    if (!summary.by_game[gameKey]) {
      summary.by_game[gameKey] = { clips: 0, bytes: 0 };
    }
    summary.by_game[gameKey].clips += 1;
    summary.by_game[gameKey].bytes += size;
  }
  return summary;
}

function renderStorageSummary() {
  if (!dom.storageSummaryStrip) return;
  const summary = state.storageSummary || computeLocalStorageSummary(state.clips);
  const parts = [
    `${summary.total_clips || 0} klip`,
    formatBytesCompact(summary.total_bytes || 0),
  ];

  const byGameEntries = Object.entries(summary.by_game || {}).filter(
    ([, stats]) => (stats?.clips || 0) > 0 || (stats?.bytes || 0) > 0
  );
  const gameOrder = { cs2: 0, lol: 1, test: 2, exports: 3 };
  byGameEntries.sort(([aKey, aVal], [bKey, bVal]) => {
    const aNorm = aKey.toLowerCase();
    const bNorm = bKey.toLowerCase();
    const aOrd = gameOrder[aNorm] ?? 99;
    const bOrd = gameOrder[bNorm] ?? 99;
    if (aOrd !== bOrd) return aOrd - bOrd;
    return (bVal?.bytes || 0) - (aVal?.bytes || 0);
  });

  for (const [gameKey, stats] of byGameEntries) {
    const label = getGameBadgeDisplay(gameKey.toLowerCase()).text;
    parts.push(`${label}: ${formatBytesCompact(stats.bytes || 0)}`);
  }

  dom.storageSummaryStrip.textContent = parts.join(" · ");
}

async function refreshStorageSummary() {
  try {
    const summary = await invokeCmd("get_storage_summary");
    if (summary && typeof summary === "object") {
      state.storageSummary = summary;
    } else {
      state.storageSummary = computeLocalStorageSummary(state.clips);
    }
  } catch (_) {
    state.storageSummary = computeLocalStorageSummary(state.clips);
  }
  renderStorageSummary();
}

function getFilteredClips() {
  const q = state.searchQuery.trim().toLowerCase();
  return state.clips.filter((clip) => {
    const cat = getClipFolderCategory(clip);
    if (state.filterGame === "favorites") {
      if (!clip.favorite) return false;
    } else if (state.filterGame !== "all" && cat !== state.filterGame) {
      return false;
    }
    if (!q) return true;

    const meta = getClipMeta(clip);
    const title = String(clip?.title ?? meta?.title ?? "").toLowerCase();
    const fname = getClipFilename(clip).toLowerCase();
    const tag = getClipPrimaryTag(clip).toLowerCase();
    const mapName = String(clip?.map_name ?? meta?.map_name ?? "").toLowerCase();
    const champion = String(clip?.champion ?? meta?.champion ?? "").toLowerCase();
    const weapons = (Array.isArray(clip?.weapons) ? clip.weapons : meta?.weapons || [])
      .join(" ")
      .toLowerCase();
    const matchInfo = String(clip?.match_info ?? meta?.match_info ?? "").toLowerCase();
    const markersText = getClipMarkers(clip)
      .map((m) => `${m.label || ""} ${m.detail || ""}`)
      .join(" ")
      .toLowerCase();

    return (
      title.includes(q) ||
      fname.includes(q) ||
      tag.includes(q) ||
      cat.includes(q) ||
      mapName.includes(q) ||
      champion.includes(q) ||
      weapons.includes(q) ||
      matchInfo.includes(q) ||
      markersText.includes(q)
    );
  });
}

function renderBulkActionBar() {
  if (!dom.bulkActionBar) return;
  dom.btnToggleMultiselect.classList.toggle("active", state.multiSelectMode);
  dom.btnToggleMultiselect.textContent = state.multiSelectMode ? "Seçimi Kapat" : "Toplu Seç";
  dom.bulkActionBar.classList.toggle("hidden", !state.multiSelectMode);

  if (!state.multiSelectMode) {
    dom.bulkDeleteConfirmBox.classList.add("hidden");
    return;
  }

  let selectedCount = 0;
  let selectedBytes = 0;
  for (const clip of state.clips) {
    if (state.selectedClipIds.has(clip.id)) {
      selectedCount += 1;
      selectedBytes += Number(clip.size_bytes) || 0;
    }
  }

  dom.bulkSelectedText.textContent = `${selectedCount} klip seçili (${formatBytesCompact(selectedBytes)})`;
  dom.btnBulkDelete.disabled = selectedCount === 0;
  if (selectedCount === 0) {
    dom.bulkDeleteConfirmBox.classList.add("hidden");
  }

  const filtered = getFilteredClips();
  const allFilteredSelected =
    filtered.length > 0 && filtered.every((c) => state.selectedClipIds.has(c.id));
  dom.btnBulkSelectAll.textContent = allFilteredSelected ? "Seçimi Temizle" : "Tümünü Seç";
  dom.btnBulkSelectAll.disabled = filtered.length === 0;
}

function renderClipsList() {
  dom.clipsCountBadge.textContent = String(state.clips.length);
  const filtered = getFilteredClips();

  if (filtered.length === 0) {
    dom.clipsList.innerHTML = `<div class="sidebar-empty">${
      state.clips.length === 0
        ? "Klip klasöründe henüz kayıtlı klip bulunamadı."
        : "Arama veya filtre kriterlerine uygun klip yok."
    }</div>`;
    renderBulkActionBar();
    return;
  }

  dom.clipsList.innerHTML = filtered
    .map((clip) => {
      const cat = getClipFolderCategory(clip);
      const badge = getGameBadgeDisplay(cat);
      const tag = getClipPrimaryTag(clip);
      const durSecs = getClipDurationSecs(clip);
      const markers = getClipMarkers(clip);
      const selected = clip.id === state.selectedClipId;
      const checked = state.selectedClipIds.has(clip.id);
      const dateStr = formatDateTr(getClipCreatedAt(clip));
      const sizeStr = formatSizeMb(clip.size_bytes);
      const displayTitle = getClipDisplayTitle(clip);
      const filename = getClipFilename(clip);
      const titleTooltip =
        displayTitle !== filename ? `${displayTitle} (${filename})` : filename;
      const contextChipsHtml = renderContextChipsHtml(clip);
      const fav = Boolean(clip.favorite);

      return `
        <div class="clip-card ${selected ? "selected" : ""} ${state.multiSelectMode && checked ? "is-checked" : ""}" role="button" tabindex="0" data-clip-id="${escapeHtml(clip.id)}">
          <div class="clip-card-top">
            <div class="clip-badges">
              ${
                state.multiSelectMode
                  ? `<input type="checkbox" class="clip-select-checkbox" data-clip-id="${escapeHtml(clip.id)}" ${checked ? "checked" : ""} aria-label="Klibi seç" />`
                  : ""
              }
              <span class="game-badge ${badge.cls}">${escapeHtml(badge.text)}</span>
              ${tag ? `<span class="tag-badge">${escapeHtml(formatPrimaryTag(tag))}</span>` : ""}
            </div>
            <div class="clip-card-top-right">
              <button type="button" class="btn-favorite ${fav ? "is-fav" : ""}" data-action="toggle-favorite" data-clip-id="${escapeHtml(clip.id)}" title="${fav ? "Favorilerden çıkar" : "Favorilere ekle"}" aria-label="${fav ? "Favorilerden çıkar" : "Favorilere ekle"}" aria-pressed="${fav ? "true" : "false"}">${fav ? "★" : "☆"}</button>
              <span class="clip-duration-badge">${durSecs > 0 ? formatTime(durSecs) : "--:--"}</span>
            </div>
          </div>
          <div class="clip-card-name" title="${escapeHtml(titleTooltip)}">${escapeHtml(displayTitle)}</div>
          ${contextChipsHtml ? `<div class="clip-meta-chips">${contextChipsHtml}</div>` : ""}
          <div class="clip-card-meta">
            <div class="clip-card-meta-left">
              <span>${escapeHtml(sizeStr)}</span>
              <span>·</span>
              <span>${escapeHtml(dateStr)}</span>
            </div>
            ${
              markers.length > 0
                ? `<span class="marker-count-pill" title="Olay işaretçisi sayısı">${markers.length} olay</span>`
                : ""
            }
          </div>
        </div>
      `;
    })
    .join("");

  renderBulkActionBar();
}

// ============================================================================
// Web Audio API 3-Track Live Mixer
// ============================================================================
function getOrCreateAudioContext() {
  if (!state.audioCtx) {
    const AudioCtx = window.AudioContext || window.webkitAudioContext;
    if (AudioCtx) {
      state.audioCtx = new AudioCtx();
    }
  }
  if (state.audioCtx && state.audioCtx.state === "suspended") {
    state.audioCtx.resume().catch(() => {});
  }
  return state.audioCtx;
}

function teardownAudioMixer() {
  for (const track of state.mixerTracks) {
    try {
      track.audioEl.pause();
      track.audioEl.removeAttribute("src");
      track.audioEl.load();
    } catch (_) {}
    try {
      track.sourceNode?.disconnect();
      track.gainNode?.disconnect();
    } catch (_) {}
  }
  state.mixerTracks = [];
}

function localizedTrackTitle(trackIndex, rawName) {
  const name = String(rawName || "");
  if (/game/i.test(name)) return "Oyun";
  if (/discord|comms/i.test(name)) return "Discord / İletişim";
  if (/mic/i.test(name)) return "Mikrofon";
  if (trackIndex === 0) return "Oyun";
  if (trackIndex === 1) return "Discord / İletişim";
  if (trackIndex === 2) return "Mikrofon";
  return rawName || `Kanal ${trackIndex + 1}`;
}

function syncAudioTracksTime(targetTime) {
  if (!Number.isFinite(targetTime)) return;
  for (const t of state.mixerTracks) {
    const dur = t.audioEl.duration;
    if (Number.isFinite(dur) && targetTime >= dur - 0.05) {
      if (!t.audioEl.paused) {
        t.audioEl.pause();
      }
      continue;
    }
    const clamped = Number.isFinite(dur) && dur > 0 ? Math.min(targetTime, Math.max(0, dur - 0.01)) : targetTime;
    if (Math.abs(t.audioEl.currentTime - clamped) > 0.04) {
      try {
        t.audioEl.currentTime = clamped;
      } catch (_) {}
    }
  }
}

function syncAudioTracksPlay() {
  if (state.mixerTracks.length === 0) return;
  getOrCreateAudioContext();
  const target = dom.player.currentTime || 0;
  const rate = dom.player.playbackRate || 1;
  for (const t of state.mixerTracks) {
    t.audioEl.playbackRate = rate;
    const dur = t.audioEl.duration;
    if (Number.isFinite(dur) && target >= dur - 0.05) {
      if (!t.audioEl.paused) {
        t.audioEl.pause();
      }
      continue;
    }
    if (Math.abs(t.audioEl.currentTime - target) > 0.08) {
      try {
        t.audioEl.currentTime = target;
      } catch (_) {}
    }
    t.audioEl.play().catch(() => {});
  }
}

function syncAudioTracksPause() {
  for (const t of state.mixerTracks) {
    t.audioEl.pause();
  }
}

function syncAudioTracksRate(rate) {
  for (const t of state.mixerTracks) {
    t.audioEl.playbackRate = rate;
  }
}

function applyTrackGain(track) {
  const gainVal = track.muted ? 0 : track.volumePct / 100;
  if (track.gainNode && state.audioCtx) {
    track.gainNode.gain.setValueAtTime(gainVal, state.audioCtx.currentTime);
  } else if (track.audioEl) {
    track.audioEl.muted = track.muted;
    track.audioEl.volume = Math.min(1, gainVal);
  }
}

function renderMixerTracksUI() {
  if (state.mixerTracks.length > 0) {
    dom.mixerModeBadge.textContent = `${state.mixerTracks.length} Ayrı Ses Kanalı (Canlı)`;
    dom.mixerModeBadge.style.color = "#6ee7b7";
    dom.mixerModeBadge.style.borderColor = "var(--accent-border)";
    dom.mixerFallbackBanner.classList.add("hidden");

    dom.mixerTracksGrid.innerHTML = state.mixerTracks
      .map((track, idx) => {
        const title = localizedTrackTitle(track.track_index, track.name);
        const dotClass = `track-dot-${track.track_index % 3}`;
        return `
          <div class="mixer-track-box ${track.muted ? "is-muted" : ""}" data-track-idx="${idx}">
            <div class="mixer-track-top">
              <div class="mixer-track-title">
                <span class="track-dot ${dotClass}"></span>
                <span>${escapeHtml(title)}</span>
              </div>
              <button type="button" class="btn-mute ${track.muted ? "muted" : ""}" data-action="toggle-mute" data-track-idx="${idx}">
                ${track.muted ? "Sessizde" : "Ses Açık"}
              </button>
            </div>
            <div class="mixer-slider-row">
              <input type="range" class="mixer-slider" min="0" max="150" step="1" value="${track.volumePct}" data-action="track-volume" data-track-idx="${idx}" aria-label="${escapeHtml(title)} ses seviyesi" />
              <span class="mixer-pct">${track.volumePct}%</span>
            </div>
          </div>
        `;
      })
      .join("");
  } else {
    dom.mixerModeBadge.textContent = "Standart Ses Modu";
    dom.mixerModeBadge.style.color = "var(--text-secondary)";
    dom.mixerModeBadge.style.borderColor = "var(--border)";
    dom.mixerFallbackBanner.classList.remove("hidden");
    dom.mixerFallbackText.textContent = state.systemInfo.ffmpeg_available
      ? "Bu klipte ayrıştırılabilir çoklu ses kanalı bulunamadı; normal video sesi kullanılıyor."
      : "FFmpeg bulunamadığı için çok kanallı canlı miksaj devre dışı; normal video sesi kullanılıyor.";

    dom.mixerTracksGrid.innerHTML = `
      <div class="mixer-track-box ${state.fallbackVideoMuted ? "is-muted" : ""}">
        <div class="mixer-track-top">
          <div class="mixer-track-title">
            <span class="track-dot track-dot-0"></span>
            <span>Video Ana Sesi</span>
          </div>
          <button type="button" class="btn-mute ${state.fallbackVideoMuted ? "muted" : ""}" data-action="fallback-mute">
            ${state.fallbackVideoMuted ? "Sessizde" : "Ses Açık"}
          </button>
        </div>
        <div class="mixer-slider-row">
          <input type="range" class="mixer-slider" min="0" max="100" step="1" value="${state.fallbackVideoVolumePct}" data-action="fallback-volume" aria-label="Video ana ses seviyesi" />
          <span class="mixer-pct">${state.fallbackVideoVolumePct}%</span>
        </div>
      </div>
    `;
  }
}

async function setupAudioMixerForClip(clip, loadSeq) {
  teardownAudioMixer();
  dom.mixerModeBadge.textContent = "Ses kanalları hazırlanıyor...";
  dom.mixerFallbackBanner.classList.add("hidden");
  dom.mixerTracksGrid.innerHTML = "";

  try {
    const previewTracks = await invokeCmd("prepare_audio_tracks", { clipId: clip.id });
    if (loadSeq !== state.clipLoadSeq) return; // user switched clip while loading

    if (Array.isArray(previewTracks) && previewTracks.length > 0) {
      dom.player.muted = true;
      const ctx = getOrCreateAudioContext();
      let fallbackTriggered = false;

      state.mixerTracks = previewTracks.map((t, idx) => {
        const audioEl = new Audio();
        audioEl.crossOrigin = "anonymous";
        audioEl.preload = "auto";
        audioEl.playbackRate = state.playbackRate || dom.player.playbackRate || 1;

        audioEl.addEventListener("loadedmetadata", () => {
          if (loadSeq !== state.clipLoadSeq || fallbackTriggered) return;
          const target = dom.player.currentTime || 0;
          const dur = audioEl.duration;
          if (Number.isFinite(dur) && dur > 0) {
            if (target >= dur - 0.05) {
              audioEl.pause();
              return;
            }
            const clamped = Math.min(target, Math.max(0, dur - 0.01));
            if (Math.abs(audioEl.currentTime - clamped) > 0.04) {
              try {
                audioEl.currentTime = clamped;
              } catch (_) {}
            }
          }
          if (!dom.player.paused) {
            audioEl.play().catch(() => {});
          }
        });

        audioEl.addEventListener("error", () => {
          if (loadSeq !== state.clipLoadSeq || !audioEl.getAttribute("src") || fallbackTriggered) {
            return;
          }
          fallbackTriggered = true;
          teardownAudioMixer();
          dom.player.muted = state.fallbackVideoMuted;
          dom.player.volume = state.fallbackVideoVolumePct / 100;
          renderMixerTracksUI();
          showToast(
            "Ses Önizleme Yedeği",
            "Çok kanallı ses önizlemesi yüklenemedi, standart video sesi aktif.",
            "info",
            3500
          );
        });

        audioEl.src = buildPreviewAudioUrl(t.filename);

        let sourceNode = null;
        let gainNode = null;
        if (ctx) {
          try {
            sourceNode = ctx.createMediaElementSource(audioEl);
            gainNode = ctx.createGain();
            gainNode.gain.value = 1.0;
            sourceNode.connect(gainNode);
            gainNode.connect(ctx.destination);
          } catch (_) {
            sourceNode = null;
            gainNode = null;
          }
        }

        return {
          track_index: t.track_index,
          stream_index: t.stream_index ?? idx,
          name: t.name,
          filename: t.filename,
          audioEl,
          sourceNode,
          gainNode,
          volumePct: 100,
          muted: false,
        };
      });

      syncAudioTracksTime(dom.player.currentTime || 0);
      if (!dom.player.paused) {
        syncAudioTracksPlay();
      }
    } else {
      dom.player.muted = state.fallbackVideoMuted;
      dom.player.volume = state.fallbackVideoVolumePct / 100;
    }
  } catch (err) {
    if (loadSeq !== state.clipLoadSeq) return;
    dom.player.muted = state.fallbackVideoMuted;
    dom.player.volume = state.fallbackVideoVolumePct / 100;
  }

  renderMixerTracksUI();
}

// ============================================================================
// Clip Selection, Timeline, Trim & Markers
// ============================================================================
function getSelectedClip() {
  return state.clips.find((c) => c.id === state.selectedClipId) || null;
}

function updatePlaybackUI() {
  const paused = dom.player.paused;
  dom.iconPlay.classList.toggle("hidden", !paused);
  dom.iconPause.classList.toggle("hidden", paused);
  dom.playPauseLabel.textContent = paused ? "Oynat" : "Duraklat";
  dom.playerCenterBadge.classList.toggle("hidden", !paused);
}

function updateTimelineVisuals() {
  const dur = state.durationSecs > 0 ? state.durationSecs : 1;
  const cur = Math.min(Math.max(dom.player.currentTime || 0, 0), dur);

  const curPct = (cur / dur) * 100;
  const startPct = (state.trimStart / dur) * 100;
  const endPct = (state.trimEnd / dur) * 100;

  dom.currentTimeText.textContent = formatTime(cur);
  dom.totalTimeText.textContent = formatTime(state.durationSecs);

  dom.scrubPlayed.style.width = `${curPct}%`;
  dom.scrubPlayhead.style.left = `${curPct}%`;

  dom.scrubDimLeft.style.width = `${startPct}%`;
  dom.scrubDimRight.style.width = `${Math.max(0, 100 - endPct)}%`;
  dom.scrubTrimBand.style.left = `${startPct}%`;
  dom.scrubTrimBand.style.width = `${Math.max(0, endPct - startPct)}%`;

  dom.trimSliderFill.style.left = `${startPct}%`;
  dom.trimSliderFill.style.width = `${Math.max(0, endPct - startPct)}%`;

  dom.trimStartDisplay.textContent = formatTime(state.trimStart);
  dom.trimEndDisplay.textContent = formatTime(state.trimEnd);
  dom.trimDurationDisplay.textContent = formatTime(Math.max(0, state.trimEnd - state.trimStart));
}

function setTrimBounds(startSecs, endSecs) {
  const dur = Math.max(state.durationSecs, 0);
  if (dur <= 0) {
    state.trimStart = 0;
    state.trimEnd = 0;
  } else {
    const gap = Math.min(MIN_TRIM_GAP_SECS, dur);
    let s = Math.max(0, Math.min(startSecs, dur - gap));
    let e = Math.min(dur, Math.max(endSecs, s + gap));
    state.trimStart = s;
    state.trimEnd = e;
  }

  dom.trimStartRange.max = String(dur || 100);
  dom.trimEndRange.max = String(dur || 100);
  dom.trimStartRange.value = String(state.trimStart);
  dom.trimEndRange.value = String(state.trimEnd);
  updateTimelineVisuals();
}

function seekTo(seconds) {
  const dur = state.durationSecs || dom.player.duration || 0;
  const clamped = Math.max(0, Math.min(seconds, dur || seconds));
  dom.player.currentTime = clamped;
  syncAudioTracksTime(clamped);
  updateTimelineVisuals();
}

function renderClipMarkers(clip) {
  const markers = getClipMarkers(clip);
  const durMs = (clip?.duration_ms ?? getClipMeta(clip)?.duration_ms ?? state.durationSecs * 1000) || 0;

  dom.markerPinsLayer.innerHTML = "";
  dom.markerChipsRow.innerHTML = "";

  if (markers.length === 0) {
    dom.markerChipsRow.classList.add("hidden");
    return;
  }

  dom.markerChipsRow.classList.remove("hidden");

  markers.forEach((marker) => {
    const offsetMs = Number(marker.offset_ms || 0);
    const pct = durMs > 0 ? Math.max(0, Math.min(100, (offsetMs / durMs) * 100)) : 0;
    const targetSeekSecs = Math.max(0, offsetMs / 1000 - 2);
    const label = marker.label || marker.kind || "Olay";
    const detail = marker.detail ? ` — ${marker.detail}` : "";

    // Pin on scrub bar
    const pin = document.createElement("button");
    pin.type = "button";
    pin.className = "marker-pin";
    pin.style.left = `${pct}%`;
    pin.setAttribute("aria-label", `${label}${detail}`);
    pin.innerHTML = `
      <span class="marker-pin-dot"></span>
      <span class="marker-tooltip">
        <strong>${escapeHtml(label)}</strong>${marker.detail ? `<small>${escapeHtml(marker.detail)}</small>` : ""}
        <small>@ ${formatTime(offsetMs / 1000)}</small>
      </span>
    `;
    pin.addEventListener("pointerdown", (e) => e.stopPropagation());
    pin.addEventListener("click", (e) => {
      e.stopPropagation();
      seekTo(targetSeekSecs);
    });
    dom.markerPinsLayer.appendChild(pin);

    // Quick jump chip below timeline
    const chip = document.createElement("button");
    chip.type = "button";
    chip.className = "marker-chip-btn";
    chip.innerHTML = `
      <span>${escapeHtml(label)}${marker.detail ? ` (${escapeHtml(marker.detail)})` : ""}</span>
      <span class="marker-chip-time">${formatTime(offsetMs / 1000)}</span>
    `;
    chip.addEventListener("click", () => {
      seekTo(targetSeekSecs);
    });
    dom.markerChipsRow.appendChild(chip);
  });
}

function updateActiveClipHeader(clip) {
  if (!clip) return;
  const cat = getClipFolderCategory(clip);
  const badge = getGameBadgeDisplay(cat);
  const meta = getClipMeta(clip);
  const tag = getClipPrimaryTag(clip);
  const fav = Boolean(clip.favorite);
  const displayTitle = getClipDisplayTitle(clip);
  const filename = getClipFilename(clip);

  dom.btnActiveFavorite.textContent = fav ? "★" : "☆";
  dom.btnActiveFavorite.classList.toggle("is-fav", fav);
  dom.btnActiveFavorite.setAttribute("aria-pressed", fav ? "true" : "false");
  dom.btnActiveFavorite.title = fav ? "Favorilerden çıkar" : "Favorilere ekle";

  dom.activeGameBadge.textContent = badge.text;
  dom.activeGameBadge.className = `game-badge ${badge.cls}`;
  if (tag) {
    dom.activeTagBadge.textContent = formatPrimaryTag(tag);
    dom.activeTagBadge.classList.remove("hidden");
  } else {
    dom.activeTagBadge.classList.add("hidden");
  }

  dom.activeClipName.textContent = displayTitle;
  dom.activeClipName.title = displayTitle !== filename ? `${displayTitle} (${filename})` : filename;

  const chipsHtml = renderContextChipsHtml(clip);
  dom.activeClipContextChips.innerHTML = chipsHtml;
  dom.activeClipContextChips.classList.toggle("hidden", !chipsHtml);

  const specW = clip.width ?? meta?.width;
  const specH = clip.height ?? meta?.height;
  const specFps = clip.fps ?? meta?.fps;
  const specCodec = clip.codec ?? meta?.codec;
  dom.activeClipSpecs.textContent =
    specW && specH
      ? `${specW}×${specH} · ${specFps || 60} FPS · ${String(specCodec || "H264").toUpperCase()}`
      : "MP4 Video";
  dom.activeClipSize.textContent = formatSizeMb(clip.size_bytes);
  dom.activeClipDate.textContent = formatDateTr(getClipCreatedAt(clip));
}

function openClipRename() {
  const clip = getSelectedClip();
  if (!clip) return;
  state.isRenamingTitle = true;
  dom.activeClipName.classList.add("hidden");
  dom.btnRenameClip.classList.add("hidden");
  dom.clipRenameBox.classList.remove("hidden");
  dom.clipRenameInput.value = clip.title || "";
  dom.clipRenameInput.focus();
  dom.clipRenameInput.select();
}

function closeClipRename() {
  state.isRenamingTitle = false;
  dom.clipRenameBox.classList.add("hidden");
  dom.activeClipName.classList.remove("hidden");
  dom.btnRenameClip.classList.remove("hidden");
}

async function saveClipRename() {
  const clip = getSelectedClip();
  if (!clip) return;
  const raw = dom.clipRenameInput.value.trim();
  const newTitle = raw.length > 0 ? raw : null;

  dom.btnRenameSave.disabled = true;
  try {
    const updated = await invokeCmd("rename_clip_title", {
      clipId: clip.id,
      title: newTitle,
    });
    const idx = state.clips.findIndex((c) => c.id === clip.id);
    if (idx !== -1 && updated) {
      state.clips[idx] = { ...state.clips[idx], ...updated };
    }
    const current = state.clips.find((c) => c.id === clip.id) || clip;
    closeClipRename();
    updateActiveClipHeader(current);
    renderClipsList();
    showToast("Başlık Güncellendi", getClipDisplayTitle(current), "success", 2500);
  } catch (err) {
    showToast("Başlık Güncellenemedi", err?.message || String(err), "error");
  } finally {
    dom.btnRenameSave.disabled = false;
  }
}

async function toggleClipFavorite(clipId) {
  const idx = state.clips.findIndex((c) => c.id === clipId);
  if (idx === -1) return;
  const clip = state.clips[idx];
  const nextFav = !clip.favorite;

  try {
    const updated = await invokeCmd("set_clip_favorite", {
      clipId,
      favorite: nextFav,
    });
    state.clips[idx] = updated ? { ...clip, ...updated } : { ...clip, favorite: nextFav };
    if (state.selectedClipId === clipId) {
      updateActiveClipHeader(state.clips[idx]);
    }
    renderClipsList();
    await refreshStorageSummary();
  } catch (err) {
    showToast("Favori Güncellenemedi", err?.message || String(err), "error");
  }
}

async function selectClip(clipId) {
  const clip = state.clips.find((c) => c.id === clipId);
  if (!clip) return;

  state.selectedClipId = clip.id;
  state.clipLoadSeq += 1;
  const loadSeq = state.clipLoadSeq;

  // Reset inline states
  closeClipRename();
  dom.deleteConfirmBox.classList.add("hidden");
  dom.btnDeleteClip.classList.remove("hidden");

  renderClipsList();

  dom.workspaceEmpty.classList.add("hidden");
  dom.workspaceEditor.classList.remove("hidden");

  // Header metadata
  updateActiveClipHeader(clip);

  // Reset playback state
  dom.player.pause();
  state.durationSecs = getClipDurationSecs(clip);
  setTrimBounds(0, state.durationSecs);
  renderClipMarkers(clip);

  // Load video source
  const desiredRate = Number(dom.playbackRateSelect.value) || state.playbackRate || 1;
  state.playbackRate = desiredRate;
  dom.player.src = buildClipMediaUrl(clip.id);
  dom.player.load();
  dom.player.playbackRate = desiredRate;
  updatePlaybackUI();
  updateTimelineVisuals();

  // Prepare 3-track audio mixer
  await setupAudioMixerForClip(clip, loadSeq);
}

function togglePlayPause() {
  if (!state.selectedClipId) return;
  getOrCreateAudioContext();
  if (dom.player.paused) {
    if (
      state.trimPreviewLoop &&
      (dom.player.currentTime < state.trimStart || dom.player.currentTime >= state.trimEnd)
    ) {
      seekTo(state.trimStart);
    }
    dom.player.play().catch((err) => {
      showToast("Oynatma Hatası", err?.message || String(err), "error");
    });
  } else {
    dom.player.pause();
  }
}

function clearWorkspace() {
  state.selectedClipId = null;
  state.clipLoadSeq += 1;
  closeClipRename();
  teardownAudioMixer();
  dom.player.pause();
  dom.player.removeAttribute("src");
  dom.player.load();
  dom.workspaceEditor.classList.add("hidden");
  dom.workspaceEmpty.classList.remove("hidden");
}

// ============================================================================
// Export & Delete Clip
// ============================================================================
const EXPORT_MODE_HINTS = {
  copy: "Anında kayıpsız stream copy uygulanır; özel ses miksajı varsa ses yeniden kodlanır.",
  hq: "Tam kare hassasiyetle yüksek kaliteli H.264 yeniden kodlama uygulanır.",
  discord10: "~9.4 MB hedefi, akıllı bitrate & gerekirse 720p ölçekleme ile çıktı boyutu <10 MB olarak hedeflenir.",
};

function updateExportModeHint() {
  if (!dom.exportModeSelect || !dom.exportModeHint) return;
  dom.exportModeHint.textContent =
    EXPORT_MODE_HINTS[dom.exportModeSelect.value] || EXPORT_MODE_HINTS.copy;
}

async function exportCurrentClip() {
  const clip = getSelectedClip();
  if (!clip || state.isExporting) return;

  state.isExporting = true;
  dom.btnExportClip.disabled = true;
  dom.btnExportLabel.textContent = "Dışa Aktarılıyor...";

  try {
    let tracksPayload = [];
    if (state.mixerTracks.length > 0) {
      tracksPayload = state.mixerTracks.map((t, idx) => ({
        track_index: t.track_index,
        stream_index: t.stream_index ?? idx,
        gain: Number((t.volumePct / 100).toFixed(3)),
        muted: Boolean(t.muted),
      }));
    } else {
      const metaTracks = clip.audio_tracks ?? getClipMeta(clip)?.audio_tracks;
      if (Array.isArray(metaTracks)) {
        tracksPayload = metaTracks.map((t, pos) => ({
          track_index: t.track_index ?? pos,
          stream_index: t.stream_index ?? pos,
          gain: 1.0,
          muted: false,
        }));
      }
    }

    const mode = dom.exportModeSelect?.value || "copy";
    const reencodeVideo = mode === "hq" || mode === "discord10";
    const targetMaxMb = mode === "discord10" ? 9.8 : null;

    const request = {
      clip_id: clip.id,
      start_secs: Number(state.trimStart.toFixed(3)),
      end_secs: Number(state.trimEnd.toFixed(3)),
      tracks: tracksPayload,
      reencode_video: reencodeVideo,
      output_name: null,
      target_max_mb: targetMaxMb,
    };

    const res = await invokeCmd("export_clip", { request });
    showToast(
      "Klip Dışa Aktarıldı",
      `${res.output_path} · Boyut: ${formatSizeMb(res.size_bytes)}`,
      "success",
      6500
    );
    await Promise.all([refreshClipsOnly(), refreshStorageSummary()]);
  } catch (err) {
    showToast("Dışa Aktarma Başarısız", err?.message || String(err), "error", 6500);
  } finally {
    state.isExporting = false;
    dom.btnExportClip.disabled = false;
    dom.btnExportLabel.textContent = "Kırp ve Dışa Aktar (.mp4)";
  }
}

async function handleExportClip() {
  return exportCurrentClip();
}

async function handleDeleteConfirmed() {
  const clip = getSelectedClip();
  if (!clip) return;
  const clipId = clip.id;

  try {
    await invokeCmd("delete_clip", { clipId });
    state.selectedClipIds.delete(clipId);
    showToast("Klip Silindi", getClipDisplayTitle(clip), "success");
    clearWorkspace();
    await Promise.all([refreshClipsOnly(), refreshStorageSummary()]);
    if (state.clips.length > 0) {
      await selectClip(state.clips[0].id);
    }
  } catch (err) {
    showToast("Silme Hatası", err?.message || String(err), "error");
  }
}

async function handleBulkDeleteConfirmed() {
  const clipIds = Array.from(state.selectedClipIds);
  if (clipIds.length === 0) return;

  dom.btnBulkDeleteConfirm.disabled = true;
  try {
    const res = await invokeCmd("delete_clips_bulk", { clipIds });
    const deletedCount = Number(res?.deleted || 0);
    const freedBytes = Number(res?.freed_bytes || 0);
    const failed = Array.isArray(res?.failed) ? res.failed : [];

    const failedIds = new Set(
      failed.map((msg) => String(msg).split(":")[0]).filter(Boolean)
    );
    for (const id of clipIds) {
      if (!failedIds.has(id)) {
        state.selectedClipIds.delete(id);
      }
    }

    const activeWasDeleted =
      state.selectedClipId && clipIds.includes(state.selectedClipId) && !failedIds.has(state.selectedClipId);
    if (activeWasDeleted) {
      clearWorkspace();
    }

    dom.bulkDeleteConfirmBox.classList.add("hidden");
    if (failed.length === 0) {
      state.multiSelectMode = false;
    }

    await Promise.all([refreshClipsOnly(), refreshStorageSummary()]);

    if (activeWasDeleted && state.clips.length > 0) {
      await selectClip(state.clips[0].id);
    }

    if (failed.length > 0) {
      showToast(
        "Toplu Silme Kısmen Tamamlandı",
        `${deletedCount} silindi (${formatBytesCompact(freedBytes)}), ${failed.length} başarısız.`,
        "error",
        6500
      );
    } else {
      showToast(
        "Seçili Klipler Silindi",
        `${deletedCount} klip silindi · ${formatBytesCompact(freedBytes)} alan açıldı.`,
        "success",
        4500
      );
    }
  } catch (err) {
    showToast("Toplu Silme Hatası", err?.message || String(err), "error");
  } finally {
    dom.btnBulkDeleteConfirm.disabled = false;
  }
}

// ============================================================================
// Settings Editor (AppConfig)
// ============================================================================
function buildEventCheckboxes(container, fields, groupPrefix) {
  container.innerHTML = fields
    .map(
      ({ key, label }) => `
      <label class="event-check-item">
        <input type="checkbox" data-event-group="${groupPrefix}" data-event-key="${key}" id="cfg-${groupPrefix}-ev-${key}" />
        <span class="event-check-label">
          <strong>${escapeHtml(label)}</strong>
          <code>${escapeHtml(key)}</code>
        </span>
      </label>
    `
    )
    .join("");
}

function populateMicrophoneSelect() {
  const select = dom.cfgAudioMicDevice;
  const currentVal = state.draftConfig?.audio?.mic_device_name ?? "";
  const mics = Array.isArray(state.systemInfo.microphones) ? state.systemInfo.microphones : [];

  select.innerHTML = `<option value="">Varsayılan Mikrofon</option>`;
  for (const mic of mics) {
    const opt = document.createElement("option");
    opt.value = mic;
    opt.textContent = mic;
    select.appendChild(opt);
  }
  if (currentVal && !mics.includes(currentVal)) {
    const opt = document.createElement("option");
    opt.value = currentVal;
    opt.textContent = `${currentVal} (Bağlı Değil)`;
    select.appendChild(opt);
  }
  select.value = currentVal || "";
}

function populateMonitorSelect() {
  const select = dom.cfgVideoMonitorIndex;
  if (!select) return;
  const rawCurrent = state.draftConfig?.video?.monitor_index ?? 0;
  const currentVal = Number.isFinite(Number(rawCurrent)) ? String(Number(rawCurrent)) : "0";
  const monitors = Array.isArray(state.systemInfo.monitors) ? state.systemInfo.monitors : [];

  select.innerHTML = "";
  if (monitors.length === 0) {
    const opt = document.createElement("option");
    opt.value = "0";
    opt.textContent = "Monitör #0 (Birincil)";
    select.appendChild(opt);
  } else {
    for (const m of monitors) {
      const idx = Number(m.index ?? 0);
      const opt = document.createElement("option");
      opt.value = String(idx);
      const resLabel = m.width && m.height ? `${m.width}x${m.height}` : "Bilinmeyen";
      opt.textContent = `#${idx} — ${resLabel}${m.is_primary ? " (Birincil)" : ""}`;
      if (m.name) opt.title = m.name;
      select.appendChild(opt);
    }
  }

  const hasCurrent = Array.from(select.options).some((opt) => opt.value === currentVal);
  if (!hasCurrent) {
    const opt = document.createElement("option");
    opt.value = currentVal;
    opt.textContent = `Monitör #${currentVal} (Bağlı Değil)`;
    select.appendChild(opt);
  }
  select.value = currentVal;
}

function renderRamBadge(mib) {
  const formatted = Number.isFinite(mib) ? `${mib.toFixed(1)} MiB` : "— MiB";
  dom.ramEstimatorValue.textContent = formatted;
  dom.footerRamValue.textContent = formatted;
}

function setSettingsDirty(dirty) {
  state.settingsDirty = dirty;
  dom.settingsDirtyIndicator.classList.toggle("hidden", !dirty);
}

function normalizeVideoCodec(codec) {
  const val = String(codec || "").trim().toLowerCase();
  if (val === "h264" || val === "hevc" || val === "av1") return val;
  return "auto";
}

function populateSettingsForm(cfg) {
  if (!cfg) return;
  state.draftConfig = structuredClone(cfg);

  // general
  dom.cfgGeneralClipsDir.value = cfg.general?.clips_dir ?? "";
  dom.cfgGeneralPlaySound.checked = Boolean(cfg.general?.play_sound_on_clip);
  dom.cfgGeneralStartWindows.checked = Boolean(cfg.general?.start_with_windows);

  // video
  dom.cfgVideoPreset.value = cfg.video?.preset ?? "p1080_f60";
  dom.cfgVideoCodec.value = normalizeVideoCodec(cfg.video?.codec);
  dom.cfgVideoBitrate.value =
    cfg.video?.bitrate_mbps_override !== null && cfg.video?.bitrate_mbps_override !== undefined
      ? String(cfg.video.bitrate_mbps_override)
      : "";
  dom.cfgVideoKeyframe.value = String(cfg.video?.keyframe_interval_secs ?? 1);
  dom.cfgVideoCaptureMode.value =
    cfg.video?.capture_mode === "game_window" ? "game_window" : "display";
  populateMonitorSelect();
  dom.cfgVideoMonitorIndex.value = String(
    Number.isFinite(Number(cfg.video?.monitor_index)) ? Number(cfg.video.monitor_index) : 0
  );

  // scaling
  dom.cfgCs2Scaling.value = cfg.cs2?.scaling ?? "stretch_to_fill";
  dom.cfgLolScaling.value = cfg.lol?.scaling ?? "fit_letterbox";

  // clipping
  dom.cfgClipPreroll.value = String(cfg.clipping?.pre_roll_secs ?? 10);
  dom.cfgClipPostroll.value = String(cfg.clipping?.post_roll_secs ?? 6);
  dom.cfgClipChain.value = String(cfg.clipping?.chain_window_secs ?? 10);
  dom.cfgClipMax.value = String(cfg.clipping?.max_clip_secs ?? 60);
  const manualSecs = cfg.clipping?.manual_replay_secs ?? 45;
  dom.cfgClipManual.value = String(manualSecs);
  dom.cfgClipManualRange.value = String(Math.min(60, Math.max(30, manualSecs)));
  dom.cfgClipHotkey.value = cfg.clipping?.manual_hotkey ?? "Alt+F10";

  // audio
  dom.cfgAudioGameEnabled.checked = Boolean(cfg.audio?.game_track_enabled);
  dom.cfgAudioCommsEnabled.checked = Boolean(cfg.audio?.comms_track_enabled);
  dom.cfgAudioCommsProcess.value = cfg.audio?.comms_process_name ?? "Discord.exe";
  dom.cfgAudioMicEnabled.checked = Boolean(cfg.audio?.mic_track_enabled);
  populateMicrophoneSelect();
  dom.cfgAudioMicDevice.value = cfg.audio?.mic_device_name ?? "";
  const audioBitrateStr = String(cfg.audio?.track_bitrate_kbps ?? 192);
  if (!Array.from(dom.cfgAudioBitrate.options).some((opt) => opt.value === audioBitrateStr)) {
    const customOpt = document.createElement("option");
    customOpt.value = audioBitrateStr;
    customOpt.textContent = `${audioBitrateStr} kbps (Özel)`;
    dom.cfgAudioBitrate.appendChild(customOpt);
  }
  dom.cfgAudioBitrate.value = audioBitrateStr;

  const hype = cfg.audio?.hype_detector || {};
  dom.cfgHypeEnabled.checked = hype.enabled !== undefined ? Boolean(hype.enabled) : true;
  dom.cfgHypeSensitivity.value = ["low", "medium", "high"].includes(hype.sensitivity)
    ? hype.sensitivity
    : "medium";
  dom.cfgHypeCooldown.value = String(hype.cooldown_secs ?? 60);
  dom.cfgHypeBothChannels.checked =
    hype.require_both_channels_when_available !== undefined
      ? Boolean(hype.require_both_channels_when_available)
      : true;

  // cs2
  dom.cfgCs2Enabled.checked = Boolean(cfg.cs2?.enabled);
  dom.cfgCs2Port.value = String(cfg.cs2?.gsi_port ?? 47321);
  dom.cfgCs2Token.value = cfg.cs2?.gsi_token ?? "clutchbox_local_token";
  for (const { key } of CS2_EVENT_FIELDS) {
    const el = document.getElementById(`cfg-cs2-ev-${key}`);
    if (el) el.checked = Boolean(cfg.cs2?.events?.[key]);
  }

  // lol
  dom.cfgLolEnabled.checked = Boolean(cfg.lol?.enabled);
  dom.cfgLolPoll.value = String(cfg.lol?.poll_interval_ms ?? 500);
  for (const { key } of LOL_EVENT_FIELDS) {
    const el = document.getElementById(`cfg-lol-ev-${key}`);
    if (el) el.checked = Boolean(cfg.lol?.events?.[key]);
  }

  setSettingsDirty(false);
}

function readConfigFromForm() {
  const base = state.draftConfig || state.savedConfig || {};
  const parseIntOr = (val, fallback, min = 0) => {
    const n = parseInt(val, 10);
    return Number.isFinite(n) ? Math.max(min, n) : fallback;
  };
  const rawBitrate = dom.cfgVideoBitrate.value.trim();
  const parsedBitrate = rawBitrate === "" ? null : parseFloat(rawBitrate);

  const cs2Events = {};
  for (const { key } of CS2_EVENT_FIELDS) {
    cs2Events[key] = Boolean(document.getElementById(`cfg-cs2-ev-${key}`)?.checked);
  }

  const lolEvents = {};
  for (const { key } of LOL_EVENT_FIELDS) {
    lolEvents[key] = Boolean(document.getElementById(`cfg-lol-ev-${key}`)?.checked);
  }

  const micVal = dom.cfgAudioMicDevice.value;

  return {
    general: {
      clips_dir: dom.cfgGeneralClipsDir.value.trim() || base.general?.clips_dir || "",
      start_with_windows: Boolean(dom.cfgGeneralStartWindows.checked),
      play_sound_on_clip: Boolean(dom.cfgGeneralPlaySound.checked),
    },
    video: {
      preset: dom.cfgVideoPreset.value,
      codec: normalizeVideoCodec(dom.cfgVideoCodec.value || base.video?.codec),
      bitrate_mbps_override:
        parsedBitrate !== null && Number.isFinite(parsedBitrate) && parsedBitrate > 0
          ? parsedBitrate
          : null,
      keyframe_interval_secs: parseIntOr(dom.cfgVideoKeyframe.value, 1, 1),
      capture_mode: dom.cfgVideoCaptureMode.value === "game_window" ? "game_window" : "display",
      monitor_index: parseIntOr(dom.cfgVideoMonitorIndex.value, 0, 0),
    },
    clipping: {
      pre_roll_secs: parseIntOr(dom.cfgClipPreroll.value, 10, 1),
      post_roll_secs: parseIntOr(dom.cfgClipPostroll.value, 6, 1),
      chain_window_secs: parseIntOr(dom.cfgClipChain.value, 10, 0),
      max_clip_secs: parseIntOr(dom.cfgClipMax.value, 60, 10),
      manual_replay_secs: parseIntOr(dom.cfgClipManual.value, 45, 10),
      manual_hotkey: dom.cfgClipHotkey.value.trim() || "Alt+F10",
    },
    audio: {
      game_track_enabled: Boolean(dom.cfgAudioGameEnabled.checked),
      comms_track_enabled: Boolean(dom.cfgAudioCommsEnabled.checked),
      comms_process_name: dom.cfgAudioCommsProcess.value.trim() || "Discord.exe",
      mic_track_enabled: Boolean(dom.cfgAudioMicEnabled.checked),
      mic_device_name: micVal ? micVal : null,
      track_bitrate_kbps: parseIntOr(dom.cfgAudioBitrate.value, 192, 96),
      hype_detector: {
        enabled: Boolean(dom.cfgHypeEnabled.checked),
        sensitivity: ["low", "medium", "high"].includes(dom.cfgHypeSensitivity.value)
          ? dom.cfgHypeSensitivity.value
          : "medium",
        cooldown_secs: Math.min(300, parseIntOr(dom.cfgHypeCooldown.value, 60, 15)),
        require_both_channels_when_available: Boolean(dom.cfgHypeBothChannels.checked),
      },
    },
    cs2: {
      enabled: Boolean(dom.cfgCs2Enabled.checked),
      scaling: dom.cfgCs2Scaling.value,
      gsi_port: Math.min(65535, parseIntOr(dom.cfgCs2Port.value, 47321, 1024)),
      gsi_token: dom.cfgCs2Token.value.trim() || "clutchbox_local_token",
      events: cs2Events,
    },
    lol: {
      enabled: Boolean(dom.cfgLolEnabled.checked),
      scaling: dom.cfgLolScaling.value,
      poll_interval_ms: parseIntOr(dom.cfgLolPoll.value, 500, 100),
      events: lolEvents,
    },
  };
}

async function recalculateRamEstimate() {
  const config = readConfigFromForm();
  state.draftConfig = config;
  try {
    const mib = await invokeCmd("estimate_ram", { config });
    state.estimatedRamMib = mib;
    renderRamBadge(mib);
  } catch (_) {}
}

function handleSettingsChanged(immediate = false) {
  setSettingsDirty(true);
  clearTimeout(state.ramDebounceTimer);
  if (immediate) {
    recalculateRamEstimate();
  } else {
    state.ramDebounceTimer = setTimeout(recalculateRamEstimate, 120);
  }
}

async function loadSettings() {
  const res = await invokeCmd("get_settings");
  state.savedConfig = res.config;
  state.configPath = res.config_path || "";
  state.estimatedRamMib = res.estimated_ram_mib || 0;

  dom.settingsConfigPath.textContent = state.configPath || "—";
  populateSettingsForm(res.config);
  renderRamBadge(state.estimatedRamMib);
}

async function saveSettings() {
  const prevClipsDir = state.savedConfig?.general?.clips_dir ?? "";
  const config = readConfigFromForm();
  dom.btnSaveSettings.disabled = true;
  try {
    const res = await invokeCmd("save_settings", { config });
    state.savedConfig = res.config;
    state.configPath = res.config_path || state.configPath;
    state.estimatedRamMib = res.estimated_ram_mib;
    populateSettingsForm(res.config);
    renderRamBadge(state.estimatedRamMib);

    const newClipsDir = res.config?.general?.clips_dir ?? "";
    if (newClipsDir !== prevClipsDir) {
      await Promise.all([refreshClipsOnly(), refreshStorageSummary()]);
      if (state.selectedClipId && !state.clips.some((c) => c.id === state.selectedClipId)) {
        clearWorkspace();
      }
      if (!state.selectedClipId && state.clips.length > 0) {
        await selectClip(state.clips[0].id);
      }
    }

    const savedPathNote = state.configPath ? `${state.configPath} · ` : "";
    showToast(
      "Ayarlar Kaydedildi",
      `${savedPathNote}clutchbox-daemon değişiklikleri otomatik algılar (~2 sn içinde canlı uygulanır; kısayol/GSI portu değişikliği daemon yeniden başlatıldığında geçerli olur).`,
      "success",
      6500
    );
  } catch (err) {
    showToast("Kaydetme Hatası", err?.message || String(err), "error");
  } finally {
    dom.btnSaveSettings.disabled = false;
  }
}

// ============================================================================
// Data Loading
// ============================================================================
async function refreshSystemInfo() {
  state.systemInfo = await invokeCmd("get_system_info");
  renderSystemInfo();
}

async function refreshClipsOnly() {
  const clips = await invokeCmd("list_clips");
  state.clips = Array.isArray(clips) ? clips : [];
  const validIds = new Set(state.clips.map((c) => c.id));
  for (const id of Array.from(state.selectedClipIds)) {
    if (!validIds.has(id)) state.selectedClipIds.delete(id);
  }
  renderClipsList();
}

async function refreshAll() {
  try {
    await Promise.all([
      refreshSystemInfo(),
      refreshClipsOnly(),
      refreshStorageSummary(),
      loadSettings(),
    ]);
    if (!state.selectedClipId && state.clips.length > 0) {
      await selectClip(state.clips[0].id);
    } else if (state.selectedClipId) {
      const activeClip = state.clips.find((c) => c.id === state.selectedClipId);
      if (!activeClip) {
        clearWorkspace();
      } else {
        updateActiveClipHeader(activeClip);
      }
    }
  } catch (err) {
    renderStorageSummary();
    showToast("Bağlantı / Yükleme Hatası", err?.message || String(err), "error", 6500);
  }
}

// ============================================================================
// Event Listeners & Keyboard Shortcuts
// ============================================================================
function bindEvents() {
  // Navigation tabs
  dom.tabBtns.forEach((btn) => {
    btn.addEventListener("click", () => switchTab(btn.dataset.tab));
  });

  // Topbar buttons
  dom.btnOpenFolder.addEventListener("click", async () => {
    try {
      await invokeCmd("open_clips_folder");
    } catch (err) {
      showToast("Klasör Açılamadı", err?.message || String(err), "error");
    }
  });

  dom.btnRefresh.addEventListener("click", async () => {
    dom.btnRefresh.disabled = true;
    await refreshAll();
    dom.btnRefresh.disabled = false;
    showToast("Yenilendi", `${state.clips.length} klip listelendi.`, "success", 2400);
  });

  // Sidebar search, filters, multi-select & favorites
  dom.btnToggleMultiselect.addEventListener("click", () => {
    state.multiSelectMode = !state.multiSelectMode;
    if (!state.multiSelectMode) {
      state.selectedClipIds.clear();
      dom.bulkDeleteConfirmBox.classList.add("hidden");
    }
    renderClipsList();
  });

  dom.clipSearch.addEventListener("input", () => {
    state.searchQuery = dom.clipSearch.value;
    renderClipsList();
  });

  dom.filterPills.addEventListener("click", (e) => {
    const pill = e.target.closest(".filter-pill");
    if (!pill) return;
    state.filterGame = pill.dataset.filter;
    dom.filterPills.querySelectorAll(".filter-pill").forEach((p) => {
      p.classList.toggle("active", p === pill);
    });
    renderClipsList();
  });

  const toggleCardSelection = (clipId) => {
    if (state.selectedClipIds.has(clipId)) {
      state.selectedClipIds.delete(clipId);
    } else {
      state.selectedClipIds.add(clipId);
    }
    renderClipsList();
  };

  dom.clipsList.addEventListener("click", (e) => {
    const favBtn = e.target.closest('[data-action="toggle-favorite"]');
    if (favBtn) {
      e.stopPropagation();
      const clipId = favBtn.dataset.clipId;
      if (clipId) toggleClipFavorite(clipId);
      return;
    }

    const checkbox = e.target.closest(".clip-select-checkbox");
    if (checkbox) {
      e.stopPropagation();
      const clipId = checkbox.dataset.clipId;
      if (clipId) toggleCardSelection(clipId);
      return;
    }

    const card = e.target.closest(".clip-card");
    if (!card) return;
    const clipId = card.dataset.clipId;
    if (!clipId) return;

    if (state.multiSelectMode) {
      toggleCardSelection(clipId);
    } else if (clipId !== state.selectedClipId) {
      selectClip(clipId);
    }
  });

  dom.clipsList.addEventListener("keydown", (e) => {
    if (e.key !== "Enter" && e.key !== " ") return;
    const card = e.target.closest(".clip-card");
    if (!card || e.target !== card) return;
    e.preventDefault();
    const clipId = card.dataset.clipId;
    if (!clipId) return;
    if (state.multiSelectMode) {
      toggleCardSelection(clipId);
    } else if (clipId !== state.selectedClipId) {
      selectClip(clipId);
    }
  });

  dom.btnBulkSelectAll.addEventListener("click", () => {
    const filtered = getFilteredClips();
    if (filtered.length === 0) return;
    const allSelected = filtered.every((c) => state.selectedClipIds.has(c.id));
    if (allSelected) {
      for (const c of filtered) state.selectedClipIds.delete(c.id);
    } else {
      for (const c of filtered) state.selectedClipIds.add(c.id);
    }
    renderClipsList();
  });

  dom.btnBulkDelete.addEventListener("click", () => {
    const count = state.selectedClipIds.size;
    if (count === 0) return;
    dom.bulkDeleteConfirmText.textContent = `${count} klip kalıcı olarak silinsin mi?`;
    dom.bulkDeleteConfirmBox.classList.remove("hidden");
  });

  dom.btnBulkDeleteCancel.addEventListener("click", () => {
    dom.bulkDeleteConfirmBox.classList.add("hidden");
  });

  dom.btnBulkDeleteConfirm.addEventListener("click", handleBulkDeleteConfirmed);

  // Active clip header favorite & inline rename
  dom.btnActiveFavorite.addEventListener("click", () => {
    if (state.selectedClipId) toggleClipFavorite(state.selectedClipId);
  });

  dom.btnRenameClip.addEventListener("click", openClipRename);
  dom.btnRenameSave.addEventListener("click", saveClipRename);
  dom.btnRenameCancel.addEventListener("click", closeClipRename);
  dom.clipRenameInput.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      saveClipRename();
    } else if (e.key === "Escape") {
      e.preventDefault();
      closeClipRename();
    }
  });

  // Video Player events
  dom.playerClickOverlay.addEventListener("click", togglePlayPause);
  dom.btnPlayPause.addEventListener("click", togglePlayPause);

  dom.btnNudgeBack.addEventListener("click", () => {
    seekTo((dom.player.currentTime || 0) - 5);
  });
  dom.btnNudgeFwd.addEventListener("click", () => {
    seekTo((dom.player.currentTime || 0) + 5);
  });

  dom.toggleTrimPreview.addEventListener("change", () => {
    state.trimPreviewLoop = dom.toggleTrimPreview.checked;
    if (
      state.trimPreviewLoop &&
      (dom.player.currentTime < state.trimStart || dom.player.currentTime >= state.trimEnd)
    ) {
      seekTo(state.trimStart);
    }
  });

  dom.playbackRateSelect.addEventListener("change", () => {
    const rate = Number(dom.playbackRateSelect.value) || 1;
    state.playbackRate = rate;
    dom.player.playbackRate = rate;
    syncAudioTracksRate(rate);
  });

  dom.player.addEventListener("loadedmetadata", () => {
    const desiredRate = state.playbackRate || Number(dom.playbackRateSelect.value) || 1;
    if (dom.player.playbackRate !== desiredRate) {
      dom.player.playbackRate = desiredRate;
    }
    syncAudioTracksRate(desiredRate);
    if (Number.isFinite(dom.player.duration) && dom.player.duration > 0) {
      state.durationSecs = dom.player.duration;
      setTrimBounds(0, state.durationSecs);
    }
    updateTimelineVisuals();
  });

  dom.player.addEventListener("play", () => {
    updatePlaybackUI();
    syncAudioTracksPlay();
  });

  dom.player.addEventListener("pause", () => {
    updatePlaybackUI();
    syncAudioTracksPause();
  });

  dom.player.addEventListener("seeking", () => {
    syncAudioTracksTime(dom.player.currentTime);
    updateTimelineVisuals();
  });

  dom.player.addEventListener("seeked", () => {
    syncAudioTracksTime(dom.player.currentTime);
    updateTimelineVisuals();
  });

  dom.player.addEventListener("ratechange", () => {
    syncAudioTracksRate(dom.player.playbackRate || 1);
  });

  dom.player.addEventListener("waiting", () => {
    syncAudioTracksPause();
  });

  dom.player.addEventListener("playing", () => {
    syncAudioTracksPlay();
  });

  dom.player.addEventListener("ended", () => {
    if (state.trimPreviewLoop && state.trimEnd > state.trimStart) {
      seekTo(state.trimStart);
      dom.player.play().catch(() => {});
      return;
    }
    updatePlaybackUI();
    syncAudioTracksPause();
  });

  dom.player.addEventListener("timeupdate", () => {
    const cur = dom.player.currentTime || 0;
    if (state.trimPreviewLoop && state.trimEnd > state.trimStart && cur >= state.trimEnd) {
      seekTo(state.trimStart);
      if (!dom.player.paused) {
        syncAudioTracksPlay();
      }
      return;
    }

    // Gentle drift guard for synchronized multi-track <audio> elements
    if (!dom.player.paused && state.mixerTracks.length > 0) {
      for (const t of state.mixerTracks) {
        if (Number.isFinite(t.audioEl.duration) && cur >= t.audioEl.duration - 0.05) {
          if (!t.audioEl.paused) {
            t.audioEl.pause();
          }
          continue;
        }
        if (Math.abs(t.audioEl.currentTime - cur) > 0.14) {
          try {
            t.audioEl.currentTime = cur;
          } catch (_) {}
        }
      }
    }

    updateTimelineVisuals();
  });

  // Scrub bar pointer seeking
  let isScrubbing = false;
  const scrubFromClientX = (clientX) => {
    const rect = dom.scrubTrack.getBoundingClientRect();
    if (rect.width <= 0 || state.durationSecs <= 0) return;
    const ratio = Math.max(0, Math.min(1, (clientX - rect.left) / rect.width));
    seekTo(ratio * state.durationSecs);
  };

  dom.scrubTrack.addEventListener("pointerdown", (e) => {
    if (e.target.closest(".marker-pin")) return;
    isScrubbing = true;
    dom.scrubTrack.setPointerCapture(e.pointerId);
    scrubFromClientX(e.clientX);
  });

  dom.scrubTrack.addEventListener("pointermove", (e) => {
    if (!isScrubbing) return;
    scrubFromClientX(e.clientX);
  });

  dom.scrubTrack.addEventListener("pointerup", () => {
    isScrubbing = false;
  });

  // Trim sliders
  dom.trimStartRange.addEventListener("input", () => {
    const val = parseFloat(dom.trimStartRange.value) || 0;
    const maxStart = Math.max(0, state.trimEnd - MIN_TRIM_GAP_SECS);
    state.trimStart = Math.min(val, maxStart);
    dom.trimStartRange.value = String(state.trimStart);
    updateTimelineVisuals();
  });

  dom.trimEndRange.addEventListener("input", () => {
    const val = parseFloat(dom.trimEndRange.value) || 0;
    const minEnd = Math.min(state.durationSecs, state.trimStart + MIN_TRIM_GAP_SECS);
    state.trimEnd = Math.max(val, minEnd);
    dom.trimEndRange.value = String(state.trimEnd);
    updateTimelineVisuals();
  });

  dom.btnSetTrimStart.addEventListener("click", () => {
    setTrimBounds(dom.player.currentTime || 0, state.trimEnd);
  });

  dom.btnSetTrimEnd.addEventListener("click", () => {
    setTrimBounds(state.trimStart, dom.player.currentTime || state.durationSecs);
  });

  dom.btnResetTrim.addEventListener("click", () => {
    setTrimBounds(0, state.durationSecs);
  });

  // Mixer live controls (event delegation)
  dom.mixerTracksGrid.addEventListener("input", (e) => {
    const slider = e.target.closest(".mixer-slider");
    if (!slider) return;
    getOrCreateAudioContext();

    if (slider.dataset.action === "fallback-volume") {
      state.fallbackVideoVolumePct = parseInt(slider.value, 10) || 0;
      dom.player.volume = state.fallbackVideoVolumePct / 100;
      slider.parentElement.querySelector(".mixer-pct").textContent = `${state.fallbackVideoVolumePct}%`;
      return;
    }

    const idx = parseInt(slider.dataset.trackIdx, 10);
    const track = state.mixerTracks[idx];
    if (!track) return;
    track.volumePct = parseInt(slider.value, 10) || 0;
    applyTrackGain(track);
    slider.parentElement.querySelector(".mixer-pct").textContent = `${track.volumePct}%`;
  });

  dom.mixerTracksGrid.addEventListener("click", (e) => {
    const btn = e.target.closest(".btn-mute");
    if (!btn) return;
    getOrCreateAudioContext();

    if (btn.dataset.action === "fallback-mute") {
      state.fallbackVideoMuted = !state.fallbackVideoMuted;
      dom.player.muted = state.fallbackVideoMuted;
      renderMixerTracksUI();
      return;
    }

    const idx = parseInt(btn.dataset.trackIdx, 10);
    const track = state.mixerTracks[idx];
    if (!track) return;
    track.muted = !track.muted;
    applyTrackGain(track);
    renderMixerTracksUI();
  });

  // Export & Delete
  dom.exportModeSelect.addEventListener("change", updateExportModeHint);
  dom.btnExportClip.addEventListener("click", exportCurrentClip);

  dom.btnDeleteClip.addEventListener("click", () => {
    dom.btnDeleteClip.classList.add("hidden");
    dom.deleteConfirmBox.classList.remove("hidden");
  });

  dom.btnDeleteCancel.addEventListener("click", () => {
    dom.deleteConfirmBox.classList.add("hidden");
    dom.btnDeleteClip.classList.remove("hidden");
  });

  dom.btnDeleteConfirm.addEventListener("click", handleDeleteConfirmed);

  // Settings events
  dom.cfgClipManualRange.addEventListener("input", () => {
    dom.cfgClipManual.value = dom.cfgClipManualRange.value;
    handleSettingsChanged(false);
  });

  dom.cfgClipManual.addEventListener("input", () => {
    const n = parseInt(dom.cfgClipManual.value, 10);
    if (Number.isFinite(n)) {
      dom.cfgClipManualRange.value = String(Math.min(60, Math.max(30, n)));
    }
    handleSettingsChanged(false);
  });

  dom.settingsForm.addEventListener("input", (e) => {
    if (e.target === dom.cfgClipManualRange || e.target === dom.cfgClipManual) return;
    const isSelectOrCheck = e.target.tagName === "SELECT" || e.target.type === "checkbox";
    handleSettingsChanged(isSelectOrCheck);
  });

  dom.settingsForm.addEventListener("change", (e) => {
    const isSelectOrCheck = e.target.tagName === "SELECT" || e.target.type === "checkbox";
    if (isSelectOrCheck) handleSettingsChanged(true);
  });

  // Bulk CS2/LoL event toggles
  dom.settingsForm.addEventListener("click", (e) => {
    const btn = e.target.closest("[data-bulk-target]");
    if (!btn) return;
    const group = btn.dataset.bulkTarget;
    const checked = btn.dataset.bulkValue === "true";
    dom.settingsForm
      .querySelectorAll(`input[data-event-group="${group}"]`)
      .forEach((cb) => {
        cb.checked = checked;
      });
    handleSettingsChanged(true);
  });

  dom.btnInstallCs2Gsi.addEventListener("click", async () => {
    dom.btnInstallCs2Gsi.disabled = true;
    try {
      const msg = await invokeCmd("install_cs2_gsi");
      await refreshSystemInfo();
      showToast("CS2 GSI Kuruldu / Onarıldı", msg || "Yapılandırma dosyası yazıldı.", "success", 5500);
    } catch (err) {
      showToast("CS2 GSI Kurulum Hatası", err?.message || String(err), "error", 6000);
    } finally {
      dom.btnInstallCs2Gsi.disabled = false;
    }
  });

  dom.btnDiscardSettings.addEventListener("click", () => {
    if (state.savedConfig) {
      populateSettingsForm(state.savedConfig);
      recalculateRamEstimate();
      showToast("Değişiklikler Geri Alındı", "", "info", 2200);
    }
  });

  dom.btnSaveSettings.addEventListener("click", saveSettings);

  // Global keyboard shortcuts (when on Klipler tab and not typing in inputs)
  window.addEventListener("keydown", (e) => {
    if (state.activeTab !== "clips" || !state.selectedClipId) return;
    const activeEl = document.activeElement;
    const tag = activeEl?.tagName || "";
    if (tag === "INPUT" && activeEl.type !== "range" && activeEl.type !== "checkbox") return;
    if (tag === "TEXTAREA" || tag === "SELECT") return;

    if (e.code === "Space") {
      if (tag === "BUTTON" || activeEl?.classList?.contains("clip-card")) return;
      e.preventDefault();
      togglePlayPause();
    } else if (e.key === "j" || e.key === "J") {
      e.preventDefault();
      seekTo((dom.player.currentTime || 0) - 5);
    } else if (e.key === "l" || e.key === "L") {
      e.preventDefault();
      seekTo((dom.player.currentTime || 0) + 5);
    } else if (e.key === "k" || e.key === "K") {
      e.preventDefault();
      togglePlayPause();
    } else if (e.key === "[") {
      e.preventDefault();
      setTrimBounds(dom.player.currentTime || 0, state.trimEnd);
    } else if (e.key === "]") {
      e.preventDefault();
      setTrimBounds(state.trimStart, dom.player.currentTime || state.durationSecs);
    }
  });
}

// ============================================================================
// Bootstrap
// ============================================================================
async function init() {
  buildEventCheckboxes(dom.cs2EventsGrid, CS2_EVENT_FIELDS, "cs2");
  buildEventCheckboxes(dom.lolEventsGrid, LOL_EVENT_FIELDS, "lol");
  updateExportModeHint();
  bindEvents();
  await refreshAll();
}

document.addEventListener("DOMContentLoaded", init);
