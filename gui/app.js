// ScanForge desktop GUI frontend (Tauri webview).
//
// Adaptive layout (v0.3.0): wide window = side rail + work area;
// narrow window or large platform font = top bar + segmented
// Convert/Views switch + single column (em breakpoint in style.css).
// Main screen: file drop/list, units pair, big action button, and a
// "More options" disclosure with everything else. Every section label
// has an ⓘ button opening that topic's help modal; Help / ? opens the
// full grouped help. Help content comes from the one shared source in
// the Rust core via invoke("help_topics").
//
// Input-security rule: every string that came from a file, a path, the
// engine, or the help topics is inserted with textContent — never
// innerHTML.

"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const els = {
  dropzone: document.getElementById("dropzone"),
  files: document.getElementById("files"),
  destinationCard: document.getElementById("destination-card"),
  destination: document.getElementById("destination"),
  customFormats: document.getElementById("custom-formats"),
  customFormatsHint: document.getElementById("custom-formats-hint"),
  packagePreview: document.getElementById("package-preview"),
  unitsSource: document.getElementById("units-source"),
  unitsTarget: document.getElementById("units-target"),
  moreOptions: document.getElementById("more-options"),
  moreToggle: document.getElementById("more-toggle"),
  moreBody: document.getElementById("more-body"),
  mode: document.getElementById("mode"),
  modeField: document.getElementById("mode-field"),
  sampleField: document.getElementById("sample-field"),
  sampleSpacing: document.getElementById("sample-spacing"),
  reduceKind: document.getElementById("reduce-kind"),
  reduceValue: document.getElementById("reduce-value"),
  outputDir: document.getElementById("output-dir"),
  outputBrowse: document.getElementById("output-browse"),
  restart: document.getElementById("restart"),
  restartRow: document.getElementById("restart-row"),
  viewsOptions: document.getElementById("views-options"),
  viewChips: document.getElementById("view-chips"),
  sectionHeight: document.getElementById("section-height"),
  sectionThickness: document.getElementById("section-thickness"),
  imageSize: document.getElementById("image-size"),
  appearance: document.getElementById("appearance"),
  pointSize: document.getElementById("point-size"),
  fmtPng: document.getElementById("fmt-png"),
  fmtDxf: document.getElementById("fmt-dxf"),
  optDimensions: document.getElementById("opt-dimensions"),
  convert: document.getElementById("convert"),
  cancel: document.getElementById("cancel"),
  progressWrap: document.getElementById("progress-wrap"),
  progressBar: document.getElementById("progress-bar"),
  progressText: document.getElementById("progress-text"),
  results: document.getElementById("results"),
  outputButton: document.getElementById("output-button"),
  outputOverlay: document.getElementById("output-overlay"),
  outputScrim: document.getElementById("output-scrim"),
  outputPanel: document.getElementById("output-panel"),
  outputBody: document.getElementById("output-body"),
  outputStatus: document.getElementById("output-status"),
  outputClear: document.getElementById("output-clear"),
  outputX: document.getElementById("output-x"),
  outputClose: document.getElementById("output-close"),
  outputLog: document.getElementById("output-log"),
  historyList: document.getElementById("history-list"),
  historyEmpty: document.getElementById("history-empty"),
  railHelp: document.getElementById("rail-help"),
  helpBtn: document.getElementById("help-btn"),
  helpModal: document.getElementById("help-modal"),
  helpScrim: document.getElementById("help-scrim"),
  helpPanel: document.getElementById("help-panel"),
  helpTitle: document.getElementById("help-title"),
  helpBody: document.getElementById("help-body"),
  helpX: document.getElementById("help-x"),
  helpClose: document.getElementById("help-close"),
  about: document.getElementById("about"),
};

// File list state: [{path, name, description, ok}]
let files = [];
let converting = false;
let appMode = "convert"; // "convert" | "views"
let stageStarted = null;
let lastStageKey = "";

function thousands(n) {
  return Number(n).toLocaleString("en-US");
}

function humanBytes(bytes) {
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return unit === 0 ? `${bytes} B` : `${value.toFixed(1)} ${units[unit]}`;
}

function selectedViews() {
  return [...els.viewChips.querySelectorAll(".chip.on")].map(
    (chip) => chip.dataset.view
  );
}

// --- Destination package (Stage B) ---------------------------------------
// AutoCAD (DXF + E57 + texture), ReCap (E57 + LAS), 3ds Max (GLB +
// OBJ/MTL/textures), or a custom format matrix. The preview names the
// job-folder contents for the first loaded file ("name" placeholder
// before any file loads) and updates on destination/format/file
// changes. Destination + formats are mutually exclusive in the core:
// a package sends destination with formats null/empty, Custom sends
// the checked formats with destination null/empty.
function selectedCustomFormats() {
  return [...els.customFormats.querySelectorAll(".custom-format:checked")].map(
    (box) => box.value
  );
}

function destinationReady() {
  return (
    appMode === "views" ||
    els.destination.value !== "custom" ||
    selectedCustomFormats().length > 0
  );
}

function packagePreviewText() {
  const first = files.find((f) => f.ok) || files[0];
  const base =
    (first ? first.name.replace(/\.[^.]+$/, "") : "") || "name";
  const formatFiles = {
    dxf: [`${base}.dxf`],
    obj: [`${base}.obj`, `${base}.mtl`, "textures"],
    glb: [`${base}.glb`],
    e57: [`${base}.e57`],
    las: [`${base}.las`],
  };
  let parts;
  if (els.destination.value === "recap") {
    parts = [...formatFiles.e57, ...formatFiles.las];
  } else if (els.destination.value === "3dsmax") {
    parts = [...formatFiles.glb, ...formatFiles.obj];
  } else if (els.destination.value === "custom") {
    parts = selectedCustomFormats().flatMap((f) => formatFiles[f] || []);
  } else {
    parts = [...formatFiles.dxf, ...formatFiles.e57, "texture"];
  }
  parts.push("scanforge-report.txt");
  return `${parts.join(" · ")} → ${base}_scanforge/`;
}

function updatePackagePreview() {
  const custom = els.destination.value === "custom";
  els.customFormats.hidden = !custom;
  els.customFormatsHint.hidden = !(custom && selectedCustomFormats().length === 0);
  els.packagePreview.textContent = packagePreviewText();
}

function refreshConvertEnabled() {
  const viewsReady =
    appMode !== "views" ||
    ((selectedViews().length > 0 || els.sectionHeight.value.trim() !== "") &&
      (els.fmtPng.checked || els.fmtDxf.checked));
  const unitsReady =
    els.unitsSource.value !== "" &&
    !(appMode === "convert" && els.unitsSource.value === "declared");
  const ready =
    !converting &&
    files.some((f) => f.ok) &&
    unitsReady &&
    destinationReady() &&
    viewsReady;
  els.convert.disabled = !ready;
  const verb = appMode === "views" ? "generate views" : "convert";
  els.convert.textContent = converting
    ? appMode === "views"
      ? "Generating views…"
      : "Converting…"
    : !unitsReady
      ? `Select units to ${verb}`
      : files.length === 0
        ? `Add files to ${verb}`
        : !destinationReady()
          ? "Select at least one format"
          : !viewsReady
            ? "Select at least one view and format"
            : appMode === "views"
              ? "Generate Views"
              : "Convert";
}


// --- Declared units (from the file header, when present) -----------------
// Core inspect reports `declared_units` (symbol, e.g. "m") and
// `declared_units_name` (e.g. "meters"), or null when the file declares
// no units. Accept symbol/name variants defensively so a naming change
// in core cannot silently break prepopulation.
const UNIT_NAMES = {
  mm: "millimeters", cm: "centimeters", m: "meters", km: "kilometers",
  in: "inches", ft: "feet", yd: "yards", mi: "miles",
};
const UNIT_ALIASES = {
  mm: "mm", millimeter: "mm", millimeters: "mm", millimetre: "mm", millimetres: "mm",
  cm: "cm", centimeter: "cm", centimeters: "cm", centimetre: "cm", centimetres: "cm",
  m: "m", meter: "m", meters: "m", metre: "m", metres: "m",
  km: "km", kilometer: "km", kilometers: "km", kilometre: "km", kilometres: "km",
  in: "in", inch: "in", inches: "in",
  ft: "ft", foot: "ft", feet: "ft",
  yd: "yd", yard: "yd", yards: "yd",
  mi: "mi", mile: "mi", miles: "mi",
};

function normalizeDeclaredUnit(value) {
  if (value && typeof value === "object") {
    value = value.symbol || value.name || value.code || null;
  }
  if (typeof value !== "string") return null;
  return UNIT_ALIASES[value.trim().toLowerCase()] || null;
}

// Prepopulate "Units in file" from the file's declared units. Output
// units are left untouched, so the default stays "Same". Returns the
// normalized unit code, or null when the file declares none (the
// dropdown is then left unselected, exactly as before).
function applyDeclaredUnits(info) {
  if (!info) return null;
  const code = normalizeDeclaredUnit(
    info.declared_units ?? info.declared_unit ?? info.declaredUnits ??
      info.declared_units_name
  );
  if (!code) return null;
  if ([...els.unitsSource.options].some((option) => option.value === code)) {
    els.unitsSource.value = code;
    declaredUnitsApplied = true;
  }
  return code;
}

function descriptionWithUnits(description, code) {
  if (!code || /units:/i.test(description)) return description;
  return `${description} · Units: ${UNIT_NAMES[code]} (from file)`;
}

// Views metadata line: name the render type (shaded faces / textured
// faces / points) and call out undeclared units (LAS/LAZ) so the
// choice below is obviously required. Derived from the core inspect
// description; the stored description itself is unchanged.
function displayDescription(file) {
  let text = String(file.description || "");
  text = text.replace(
    /units: not declared/i,
    "units: not declared — choose below"
  );
  if (appMode === "views" && file.ok && !/views:/i.test(text)) {
    let render = "points";
    if (/\bmesh\b/i.test(text)) {
      render =
        /UV \+ texture/i.test(text) ||
        (/\btexture\b/i.test(text) && !/no texture/i.test(text))
          ? "textured faces"
          : "shaded faces";
    }
    text = `${text} · views: ${render}`;
  }
  return text;
}

// --- Progress/output overlay + execution history (v0.5.0) ----------------
// Convert/Generate opens this overlay over the app. It shows the
// execution history (design A): list of runs newest first on the
// left, selected run's progress/log/results on the right (stacked
// when narrow). The current run is pinned at the top and updates
// live. History persists across restarts (text log + metadata only,
// capped/pruned by history.js); Clear history wipes it without
// disturbing a running job. Closing the overlay does not cancel.
let outputState = "idle"; // "idle" | "running" | "done" | "error"
let outputOpener = null;
let historyEntries = [];
let currentRun = null;
let selectedRunId = null;
let declaredUnitsApplied = false;
// Desktop persistence: app-data history.json via Tauri commands
// (8 MiB budget). The Rust side caps size and writes atomically.
const HistoryLib = globalThis.ScanForgeHistory || globalThis.PlyForgeHistory;
const historyStore = HistoryLib ? HistoryLib.createHistoryStore({
  budgetBytes: 8 * 1024 * 1024,
  load: () => invoke("history_load"),
  save: (text) => invoke("history_save", { text }),
  clear: () => invoke("history_clear"),
}) : { init: async () => [], list: () => [], upsert: async () => {}, clear: async () => {} };
function releaseResultThumbnails() {
  // Desktop previews are data URLs in the results DOM; dropping the
  // nodes (clear/next run) releases them. Nothing else to revoke.
}

function setOutputState(state, label) {
  outputState = state;
  els.outputStatus.textContent = label || "";
  for (const btn of document.querySelectorAll(".output-open-btn")) {
    btn.dataset.state = state;
    btn.setAttribute("aria-label", label ? `Output (${label})` : "Output");
    const text = btn.querySelector(".output-state-text");
    if (text) text.textContent = label || "";
  }
}

function selectedRun() {
  return historyEntries.find((e) => e.id === selectedRunId) || null;
}

function renderHistoryList() {
  els.historyList.replaceChildren();
  els.historyEmpty.hidden = historyEntries.length > 0;
  for (const entry of historyEntries) {
    const li = document.createElement("li");
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className =
      "history-item" + (entry.id === selectedRunId ? " selected" : "");
    btn.setAttribute("aria-current", entry.id === selectedRunId ? "true" : "false");
    const title = document.createElement("span");
    title.className = "history-title";
    title.textContent =
      `${entry.task === "views" ? "Views" : "Convert"} — ${entry.fileName}`;
    const meta = document.createElement("span");
    meta.className = "history-meta";
    const when = new Date(entry.startedAt).toLocaleString();
    const duration = (HistoryLib ? HistoryLib.formatDuration(entry.durationMs) : "");
    meta.textContent = `${when} · `;
    const status = document.createElement("span");
    status.className = `status-${entry.status}`;
    status.textContent =
      entry.status === "done" ? "Done" : entry.status === "failed" ? "Failed" : "Running…";
    meta.appendChild(status);
    if (duration) meta.appendChild(document.createTextNode(` · ${duration}`));
    btn.append(title, meta);
    btn.addEventListener("click", () => selectRun(entry.id));
    li.appendChild(btn);
    els.historyList.appendChild(li);
  }
}

// Detail pane: selected run's log; progress + results/thumbnails
// belong to the current session's run only (persisted history is
// text + metadata), so they show only when it is selected.
function renderHistoryDetail() {
  const entry = selectedRun();
  els.outputLog.replaceChildren();
  if (entry) {
    for (const line of entry.log) {
      const div = document.createElement("div");
      div.className = line.kind ? `log-line ${line.kind}` : "log-line";
      div.textContent = line.text;
      els.outputLog.appendChild(div);
    }
  }
  const isCurrent = entry && currentRun && entry.id === currentRun.id;
  els.progressWrap.hidden = !isCurrent;
  els.results.hidden = !(isCurrent && els.results.childElementCount > 0);
}

function selectRun(id) {
  selectedRunId = id;
  renderHistoryList();
  renderHistoryDetail();
}

async function initHistory() {
  const loaded = await historyStore.init();
  historyEntries = currentRun
    ? [currentRun, ...loaded.filter((e) => e.id !== currentRun.id)]
    : loaded;
  if (!selectedRunId && historyEntries.length > 0) {
    selectedRunId = historyEntries[0].id;
  }
  renderHistoryList();
  renderHistoryDetail();
}

function persistRun(entry) {
  // Fire-and-forget: historyStore never throws (quota prunes/retries).
  historyStore.upsert(entry).then((entries) => {
    // Keep the live current run object (streaming log) in the list.
    historyEntries = entries.map((e) =>
      currentRun && e.id === currentRun.id ? currentRun : e
    );
    renderHistoryList();
  });
}

function appendOutputLog(text, kind) {
  if (currentRun) {
    currentRun.log.push({ text: String(text), kind: kind || "" });
    if (currentRun.log.length > (HistoryLib ? HistoryLib.MAX_LOG_LINES : 200)) {
      currentRun.log.splice(
        0,
        currentRun.log.length - (HistoryLib ? HistoryLib.MAX_LOG_LINES : 200)
      );
    }
  }
  if (selectedRunId === (currentRun && currentRun.id)) {
    const line = document.createElement("div");
    line.className = kind ? `log-line ${kind}` : "log-line";
    line.textContent = text;
    els.outputLog.appendChild(line);
    if (!els.outputOverlay.hidden) {
      els.outputBody.scrollTop = els.outputBody.scrollHeight;
    }
  }
}

function openOutput(opener) {
  if (opener) outputOpener = opener;
  els.outputOverlay.hidden = false;
  renderHistoryList();
  renderHistoryDetail();
  if (!els.outputPanel.contains(document.activeElement)) {
    els.outputX.focus();
  }
}

function closeOutput() {
  if (els.outputOverlay.hidden) return;
  els.outputOverlay.hidden = true;
  const target =
    outputOpener && outputOpener.getClientRects().length > 0
      ? outputOpener
      : els.outputButton;
  if (els.outputPanel.contains(document.activeElement)) target.focus();
  outputOpener = null;
}

// Clear history: wipes persisted + listed runs. A running job is
// unaffected — it stays pinned and is recorded when it finishes.
async function clearOutput() {
  await historyStore.clear();
  releaseResultThumbnails();
  els.results.replaceChildren();
  els.results.hidden = true;
  if (converting && currentRun) {
    historyEntries = [currentRun];
    selectedRunId = currentRun.id;
  } else {
    historyEntries = [];
    currentRun = null;
    selectedRunId = null;
    els.progressWrap.hidden = true;
    els.progressBar.style.width = "0%";
    els.progressText.textContent = "";
    setOutputState("idle", "");
  }
  renderHistoryList();
  renderHistoryDetail();
}

function beginOutputRun(fileNames) {
  releaseResultThumbnails();
  els.results.replaceChildren();
  els.results.hidden = true;
  currentRun = {
    id: `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`,
    task: appMode,
    fileName:
      fileNames.length === 1
        ? fileNames[0]
        : `${fileNames.length} files (${fileNames[0] || ""}…)`,
    startedAt: Date.now(),
    status: "running",
    durationMs: null,
    log: [],
  };
  historyEntries = [
    currentRun,
    ...historyEntries.filter((e) => e.id !== currentRun.id),
  ];
  selectedRunId = currentRun.id;
  els.progressWrap.hidden = false;
  els.progressBar.style.width = "0%";
  els.progressText.textContent = "Starting…";
  setOutputState("running", "Running…");
  appendOutputLog(appMode === "views" ? "Generating views…" : "Converting…");
  renderHistoryList();
  renderHistoryDetail();
  persistRun(currentRun);
  openOutput(els.outputButton);
}

function finishOutputRun(failed) {
  if (currentRun) {
    currentRun.status = failed > 0 ? "failed" : "done";
    currentRun.durationMs = Date.now() - currentRun.startedAt;
    persistRun(currentRun);
  }
  els.progressBar.style.width = "100%";
  els.progressText.textContent =
    failed > 0 ? `Done — ${failed} failed.` : "Done.";
  setOutputState(
    failed > 0 ? "error" : "done",
    failed > 0 ? `Done — ${failed} failed` : "Done"
  );
  renderHistoryList();
  renderHistoryDetail();
}

// Item 2 (v0.5.0): after a file succeeds, remove it from the upload
// box and release its memory — the run is in Output/history now.
// Failed/cancelled files stay loaded for retry. Settings are kept;
// a file-derived declared-units prepopulation resets with the file.
function clearSucceededFromUpload(succeededKeys, keyOf, releaseEntry) {
  if (succeededKeys.size === 0) return;
  const kept = [];
  for (const entry of files) {
    if (succeededKeys.has(keyOf(entry))) {
      if (releaseEntry) releaseEntry(entry);
    } else {
      kept.push(entry);
    }
  }
  files = kept;
  if (files.length === 0 && declaredUnitsApplied) {
    els.unitsSource.value = "";
    declaredUnitsApplied = false;
  }
  renderFiles();
  refreshConvertEnabled();
}

for (const btn of document.querySelectorAll(".output-open-btn")) {
  btn.addEventListener("click", () => openOutput(btn));
}
els.outputX.addEventListener("click", closeOutput);
els.outputClose.addEventListener("click", closeOutput);
els.outputScrim.addEventListener("click", closeOutput);
els.outputClear.addEventListener("click", clearOutput);
setOutputState("idle", "");
initHistory();

// --- Mode (side rail + segmented switch stay in sync) --------------------
function setAppMode(mode) {
  appMode = mode;
  for (const btn of document.querySelectorAll(".mode-btn")) {
    const on = btn.dataset.mode === mode;
    btn.classList.toggle("on", on);
    btn.setAttribute("aria-pressed", String(on));
  }
  els.viewsOptions.hidden = mode !== "views";
  els.destinationCard.hidden = mode === "views";
  els.modeField.hidden = mode === "views";
  els.sampleField.hidden = mode === "views";
  els.restartRow.hidden = mode === "views";
  els.cancel.textContent =
    mode === "views"
      ? "Cancel"
      : "Cancel (progress is saved — converting again resumes)";
  renderFiles();
  refreshConvertEnabled();
}

for (const btn of document.querySelectorAll(".mode-btn")) {
  btn.addEventListener("click", () => setAppMode(btn.dataset.mode));
}
els.viewChips.addEventListener("click", (event) => {
  const chip = event.target.closest(".chip");
  if (!chip) return;
  chip.classList.toggle("on");
  chip.setAttribute("aria-pressed", String(chip.classList.contains("on")));
  refreshConvertEnabled();
});
for (const el of [els.fmtPng, els.fmtDxf, els.sectionHeight, els.sectionThickness]) {
  el.addEventListener("input", refreshConvertEnabled);
  el.addEventListener("change", refreshConvertEnabled);
}

// --- More options disclosure ---------------------------------------------
els.moreToggle.addEventListener("click", () => {
  const open = els.moreBody.hidden;
  els.moreBody.hidden = !open;
  els.moreOptions.classList.toggle("open", open);
  els.moreToggle.setAttribute("aria-expanded", String(open));
});

// --- File list -------------------------------------------------------------
function renderFiles() {
  updatePackagePreview();
  els.files.replaceChildren();
  files.forEach((file, index) => {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = file.name;
    name.title = file.name;
    const desc = document.createElement("span");
    desc.className = file.ok ? "desc" : "desc bad";
    desc.textContent = displayDescription(file);
    desc.title = displayDescription(file);
    const remove = document.createElement("button");
    remove.className = "remove";
    remove.type = "button";
    remove.textContent = "×";
    remove.title = "Remove from list";
    remove.setAttribute("aria-label", `Remove ${file.name} from list`);
    remove.addEventListener("click", () => {
      files.splice(index, 1);
      renderFiles();
      refreshConvertEnabled();
    });
    li.append(name, desc, remove);
    els.files.appendChild(li);
  });
}

async function addPaths(paths) {
  for (const path of paths) {
    if (files.some((f) => f.path === path)) continue;
    const name = path.split(/[\\/]/).pop();
    try {
      const info = await invoke("inspect", { path });
      const declared = applyDeclaredUnits(info);
      files.push({
        path,
        name: info.name,
        description: descriptionWithUnits(info.description, declared),
        declared_units: declared,
        ok: true,
      });
    } catch (error) {
      files.push({ path, name, description: String(error), ok: false });
    }
  }
  renderFiles();
  refreshConvertEnabled();
}

// --- File picking: click, keyboard, and drag-and-drop -------------------
async function pickFiles() {
  const selected = await invoke("plugin:dialog|open", {
    options: {
      multiple: true,
      directory: false,
      filters: [{
        name: "Scan files",
        extensions: ["ply", "obj", "e57", "las", "laz", "glb"],
      }],
    },
  });
  if (Array.isArray(selected)) await addPaths(selected);
  else if (typeof selected === "string") await addPaths([selected]);
}

els.dropzone.addEventListener("click", pickFiles);
els.dropzone.addEventListener("keydown", (event) => {
  if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    pickFiles();
  }
});

listen("tauri://drag-enter", () => els.dropzone.classList.add("dragging"));
listen("tauri://drag-leave", () => els.dropzone.classList.remove("dragging"));
listen("tauri://drag-drop", async (event) => {
  els.dropzone.classList.remove("dragging");
  const paths = (event.payload && event.payload.paths) || [];
  await addPaths(paths);
});

els.outputBrowse.addEventListener("click", async () => {
  const selected = await invoke("plugin:dialog|open", {
    options: { multiple: false, directory: true },
  });
  if (typeof selected === "string") els.outputDir.value = selected;
});

// --- Options -------------------------------------------------------------
els.unitsSource.addEventListener("change", () => {
  declaredUnitsApplied = false;
  refreshConvertEnabled();
});
els.destination.addEventListener("change", () => {
  updatePackagePreview();
  refreshConvertEnabled();
});
els.customFormats.addEventListener("change", () => {
  updatePackagePreview();
  refreshConvertEnabled();
});
updatePackagePreview();
els.reduceKind.addEventListener("change", () => {
  els.reduceValue.disabled = els.reduceKind.value === "";
  els.reduceValue.placeholder =
    els.reduceKind.value === "percent" ? "25" : "500000";
});

function unitsString() {
  const source = els.unitsSource.value;
  const target = els.unitsTarget.value;
  if (!source) return "";
  // Declared-in-file source (Views): "" keeps the declared unit,
  // ":ft" scales from the declared unit to the output unit.
  if (source === "declared") return target ? `:${target}` : "";
  return target && target !== source ? `${source}:${target}` : source;
}

function reduceString() {
  const kind = els.reduceKind.value;
  const value = els.reduceValue.value.trim();
  if (!kind || !value) return "";
  return kind === "percent" ? `${value}%` : value;
}

// --- Progress ------------------------------------------------------------
listen("scanforge-progress", (event) => {
  const p = event.payload;
  const stageKey = `${p.file_index}:${p.stage}`;
  if (stageKey !== lastStageKey) {
    lastStageKey = stageKey;
    stageStarted = performance.now();
  }
  const fraction = p.total > 0 ? Math.min(1, p.done / p.total) : 1;
  els.progressWrap.hidden = false;
  els.progressBar.style.width = `${(fraction * 100).toFixed(1)}%`;
  const elapsed = stageStarted ? (performance.now() - stageStarted) / 1000 : 0;
  const rate = elapsed > 0.05 ? p.done / elapsed : 0;
  const eta =
    rate > 0 && p.done < p.total
      ? ` · ETA ${Math.ceil((p.total - p.done) / rate)}s`
      : "";
  els.progressText.textContent =
    `[${p.file_index}/${p.file_total}] ${p.file_name} — ${p.stage}` +
    `${p.resumed ? " (resumed from checkpoint)" : ""} · ` +
    `${(fraction * 100).toFixed(0)}% · ${thousands(p.done)}/${thousands(p.total)}` +
    (rate > 0 ? ` · ${thousands(Math.round(rate))}/s` : "") +
    `${eta} · output ${humanBytes(p.output_bytes)}`;
});

// --- Convert -------------------------------------------------------------
function renderResults(batch) {
  els.results.replaceChildren();
  els.results.hidden = false;
  const heading = document.createElement("div");
  heading.className = "result";
  const title = document.createElement("strong");
  title.textContent =
    batch.failed === 0
      ? `Done — ${batch.converted} converted.`
      : `Done — ${batch.converted} converted, ${batch.failed} failed.`;
  heading.appendChild(title);
  els.results.appendChild(heading);

  for (const result of batch.results) {
    appendOutputLog(
      result.ok
        ? `Converted: ${result.output} — ${result.message}` +
          (result.files && result.files.length > 0
            ? ` Files: ${result.files.join(" · ")}`
            : "")
        : `Failed: ${result.input} — ${result.message}`,
      result.ok ? "ok" : "fail"
    );
    const div = document.createElement("div");
    div.className = "result";
    const status = document.createElement("span");
    status.className = result.ok ? "ok" : "fail";
    status.textContent = result.ok ? "Converted: " : "Failed: ";
    const name = document.createElement("span");
    name.textContent = result.ok ? result.output : result.input;
    const msg = document.createElement("div");
    msg.className = "msg";
    msg.textContent = result.message;
    div.append(status, name, msg);
    if (result.ok && result.files && result.files.length > 0) {
      const list = document.createElement("div");
      list.className = "files";
      const packageLabel =
        result.destination_label ||
        (result.format_labels || []).join(", ");
      list.textContent =
        (packageLabel ? `${packageLabel}: ` : "") +
        result.files.join("  ·  ");
      div.appendChild(list);
    }
    if (result.notes && result.notes.length > 0) {
      const details = document.createElement("details");
      const summary = document.createElement("summary");
      summary.textContent = "Details";
      details.appendChild(summary);
      for (const note of result.notes) {
        const line = document.createElement("div");
        line.textContent = note;
        details.appendChild(line);
      }
      div.appendChild(details);
    }
    els.results.appendChild(div);
  }
}

els.convert.addEventListener("click", async () => {
  converting = true;
  refreshConvertEnabled();
  els.convert.hidden = true;
  els.cancel.hidden = false;
  lastStageKey = "";
  let runFailed = null;
  const queue = files.filter((f) => f.ok);
  beginOutputRun(queue.map((f) => f.name));
  try {
    if (appMode === "views") {
      const batch = await invoke("generate_views", {
        request: {
          paths: queue.map((f) => f.path),
          output_dir: els.outputDir.value.trim() || null,
          units: unitsString(),
          views: selectedViews().join(","),
          format: [
            els.fmtPng.checked ? "png" : "",
            els.fmtDxf.checked ? "dxf" : "",
          ]
            .filter(Boolean)
            .join(","),
          section: els.sectionHeight.value.trim(),
          section_thickness: els.sectionThickness.value.trim(),
          appearance: els.appearance.value,
          point_size: els.pointSize.value,
          size: Number(els.imageSize.value),
          dimensions: els.optDimensions.checked,
          reduce: reduceString(),
        },
      });
      renderViewsResults(batch);
      runFailed = batch.failed;
      clearSucceededFromUpload(
        new Set(batch.results.filter((r) => r.ok).map((r) => r.input)),
        (entry) => entry.path,
        (entry) => { entry.path = null; entry.description = ""; }
      );
      return;
    }
    const batch = await invoke("convert_files", {
      request: {
        paths: queue.map((f) => f.path),
        output_dir: els.outputDir.value.trim() || null,
        units: unitsString(),
        mode: els.mode.value,
        reduce: reduceString(),
        restart: els.restart.checked,
        // Destination package XOR custom formats (core rejects both).
        destination:
          els.destination.value === "custom" ? null : els.destination.value,
        formats:
          els.destination.value === "custom"
            ? selectedCustomFormats().join(",")
            : null,
        sample_spacing: els.sampleSpacing.value.trim(),
      },
    });
    renderResults(batch);
    runFailed = batch.failed;
    clearSucceededFromUpload(
      new Set(batch.results.filter((r) => r.ok).map((r) => r.input)),
      (entry) => entry.path,
      (entry) => { entry.path = null; entry.description = ""; }
    );
  } catch (error) {
    runFailed = 1;
    renderResults({
      converted: 0,
      failed: 1,
      results: [
        { input: "", output: "", ok: false, message: String(error), notes: [] },
      ],
    });
  } finally {
    converting = false;
    if (runFailed !== null) finishOutputRun(runFailed);
    els.convert.hidden = false;
    els.cancel.hidden = true;
    refreshConvertEnabled();
  }
});

els.cancel.addEventListener("click", async () => {
  await invoke("cancel_conversion");
  appendOutputLog("Cancelling…");
  els.progressText.textContent =
    appMode === "views"
      ? "Cancelling…"
      : "Cancelling… progress is checkpointed; converting again resumes.";
});

// --- Views results: summary, thumbnail grid, open folder -----------------
function renderViewsResults(batch) {
  els.results.replaceChildren();
  els.results.hidden = false;
  const heading = document.createElement("div");
  heading.className = "result";
  const title = document.createElement("strong");
  title.textContent =
    batch.failed === 0
      ? `Done — views generated for ${batch.done} file${batch.done === 1 ? "" : "s"}.`
      : `Done — ${batch.done} done, ${batch.failed} failed.`;
  heading.appendChild(title);
  els.results.appendChild(heading);

  for (const result of batch.results) {
    appendOutputLog(
      result.ok
        ? `Views: ${result.input} — ${result.message}`
        : `Failed: ${result.input} — ${result.message}`,
      result.ok ? "ok" : "fail"
    );
    const div = document.createElement("div");
    div.className = "result";
    const status = document.createElement("span");
    status.className = result.ok ? "ok" : "fail";
    status.textContent = result.ok ? "Views: " : "Failed: ";
    const name = document.createElement("span");
    name.textContent = result.input;
    const msg = document.createElement("div");
    msg.className = "msg";
    msg.textContent = result.message;
    div.append(status, name, msg);
    if (result.ok && result.previews && result.previews.length > 0) {
      const grid = document.createElement("div");
      grid.className = "thumbs";
      for (const preview of result.previews) {
        const figure = document.createElement("figure");
        const img = document.createElement("img");
        img.src = preview.data_url;
        img.alt = `${preview.name} view`;
        const caption = document.createElement("figcaption");
        caption.textContent = preview.name;
        figure.append(img, caption);
        grid.appendChild(figure);
      }
      div.appendChild(grid);
    }
    if (result.ok && result.files && result.files.length > 0) {
      const list = document.createElement("div");
      list.className = "files";
      list.textContent = result.files.join("  ·  ");
      div.appendChild(list);
      const open = document.createElement("button");
      open.type = "button";
      open.className = "open-folder";
      open.textContent = "Open folder";
      open.addEventListener("click", async () => {
        try {
          await invoke("open_folder", { path: result.output_dir });
        } catch (error) {
          msg.textContent = String(error);
        }
      });
      div.appendChild(open);
    }
    if (result.notes && result.notes.length > 0) {
      const details = document.createElement("details");
      const summary = document.createElement("summary");
      summary.textContent = "Details";
      details.appendChild(summary);
      for (const note of result.notes) {
        const line = document.createElement("div");
        line.textContent = note;
        details.appendChild(line);
      }
      div.appendChild(details);
    }
    els.results.appendChild(div);
  }
}

// --- Help modal ------------------------------------------------------------
// One shared content source: invoke("help_topics") returns a JSON string
// [{id, group, title, body}] from the Rust core. The primary Help / ?
// button opens all topics grouped; each section's ⓘ opens its one topic.
// Click/tap ONLY: section ⓘ modals (and Help / ?) open on click or
// finger press — never on hover. They close via Esc, ×, the bottom
// Close button, or clicking the dimmed scrim.
let helpTopics = null;
let helpTopicsPromise = null;
const helpState = { open: false, topicId: null, opener: null };

function fetchHelpTopicsRaw() {
  return invoke("help_topics");
}

function ensureHelpTopics() {
  if (!helpTopicsPromise) {
    helpTopicsPromise = (async () => {
      try {
        const parsed = JSON.parse(await fetchHelpTopicsRaw());
        helpTopics = Array.isArray(parsed) ? parsed : [];
      } catch (error) {
        helpTopics = [];
        helpTopicsPromise = null; // allow a later retry
      }
      if (helpState.open) renderHelp();
      return helpTopics;
    })();
  }
  return helpTopicsPromise;
}

// Body text: paragraphs split on blank lines; lines starting with four
// spaces are code lines and render as a code block. textContent only.
function appendHelpBody(body, container) {
  let block = null;
  const flush = () => {
    if (!block) return;
    if (block.kind === "code") {
      const pre = document.createElement("pre");
      pre.textContent = block.lines.join("\n");
      container.appendChild(pre);
    } else {
      const p = document.createElement("p");
      p.textContent = block.lines.join(" ");
      container.appendChild(p);
    }
    block = null;
  };
  for (const line of String(body || "").split("\n")) {
    if (line.trim() === "") {
      flush();
      continue;
    }
    const kind = line.startsWith("    ") ? "code" : "text";
    const text = kind === "code" ? line.slice(4) : line.trim();
    if (block && block.kind === kind) block.lines.push(text);
    else {
      flush();
      block = { kind, lines: [text] };
    }
  }
  flush();
}

function helpMessage(text) {
  const p = document.createElement("p");
  p.textContent = text;
  els.helpBody.appendChild(p);
}

function renderHelp() {
  els.helpBody.replaceChildren();
  els.helpBody.scrollTop = 0;
  if (!helpTopics) {
    els.helpTitle.textContent = "Help";
    helpMessage("Loading help…");
    return;
  }
  if (helpState.topicId) {
    const topic = helpTopics.find((t) => t.id === helpState.topicId);
    if (!topic) {
      els.helpTitle.textContent = "Help";
      helpMessage("Help is unavailable right now.");
      return;
    }
    els.helpTitle.textContent = topic.title;
    appendHelpBody(topic.body, els.helpBody);
    return;
  }
  els.helpTitle.textContent = "Help";
  if (helpTopics.length === 0) {
    helpMessage("Help is unavailable right now.");
    return;
  }
  let group = null;
  for (const topic of helpTopics) {
    if (topic.group !== group) {
      group = topic.group;
      const heading = document.createElement("h3");
      heading.textContent = group;
      els.helpBody.appendChild(heading);
    }
    const title = document.createElement("h4");
    title.textContent = topic.title;
    els.helpBody.appendChild(title);
    appendHelpBody(topic.body, els.helpBody);
  }
}

function openHelp(topicId, opener) {
  helpState.open = true;
  helpState.topicId = topicId;
  if (opener) helpState.opener = opener;
  els.helpModal.hidden = false;
  els.helpPanel.setAttribute("aria-modal", "true");
  renderHelp();
  ensureHelpTopics();
  if (!els.helpPanel.contains(document.activeElement)) {
    els.helpX.focus();
  }
}

function closeHelp() {
  if (!helpState.open) return;
  const { opener } = helpState;
  helpState.open = false;
  helpState.topicId = null;
  helpState.opener = null;
  els.helpModal.hidden = true;
  if (opener && els.helpPanel.contains(document.activeElement)) {
    opener.focus();
  }
}

// Click/tap only — no hover handler opens a help modal.
for (const btn of document.querySelectorAll("[data-help]")) {
  btn.addEventListener("click", () => openHelp(btn.dataset.help, btn));
}
els.helpScrim.addEventListener("click", closeHelp);
document.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  // Help sits above the output overlay, so it closes first.
  if (helpState.open) closeHelp();
  else closeOutput();
});
els.helpX.addEventListener("click", closeHelp);
els.helpClose.addEventListener("click", closeHelp);
for (const btn of [els.railHelp, els.helpBtn]) {
  btn.addEventListener("click", () => openHelp(null, btn));
}

// --- Startup ---------------------------------------------------------------
(async () => {
  const version = await invoke("version");
  els.about.textContent = `ScanForge ${version} · © Wade Feltman · Apache 2.0`;
  refreshConvertEnabled();
  ensureHelpTopics(); // preload so the first click-open is instant
})();
