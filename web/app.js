// ScanForge web frontend.
//
// Identical adaptive layout to the desktop GUI (v0.3.0): wide window =
// side rail + work area; narrow window or large platform font = top bar
// + segmented Convert/Views switch + single column (em breakpoint in
// style.css). Main screen: file drop/list, units pair, big action
// button, and a "More options" disclosure with everything else. Every
// section label has an ⓘ button opening that topic's help modal;
// Help / ? opens the full grouped help. Help content comes from the one
// shared source in the Rust core via the wasm help_topics() export.
//
// Powered by the same Rust engine compiled to WebAssembly (pkg/, built
// by wasm-pack in CI). Files are read locally and converted in this
// tab — nothing is uploaded. Web differences (downloads instead of an
// output folder, no checkpoint/resume, no cancel) are explained in the
// help topics, not on the main screen.
//
// Input-security rule: file names, engine messages, and help topics are
// inserted with textContent — never innerHTML.

// Engine loaded dynamically: if the WASM module fails to load, the UI
// (including every help button) must still work — a static import
// failure would kill the whole script before any handler registers.
let init, convert_hub, inspect_any, views_any, help_topics, version;

const els = {
  dropzone: document.getElementById("dropzone"),
  fileInput: document.getElementById("file-input"),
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

// File list state: [{file, name, description, ok}]
let files = [];
let converting = false;
let wasmReady = false;
let wasmFailed = false;
let initPromise = null;
let appMode = "convert"; // "convert" | "views"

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
  const ready =
    wasmReady &&
    !converting &&
    files.some((f) => f.ok) &&
    els.unitsSource.value !== "" &&
    destinationReady() &&
    viewsReady;
  els.convert.disabled = !ready;
  const verb = appMode === "views" ? "generate views" : "convert";
  els.convert.textContent = !wasmReady
    ? wasmFailed
      ? "Converter failed to load"
      : "Loading converter…"
    : converting
      ? appMode === "views"
        ? "Generating views…"
        : "Converting…"
      : els.unitsSource.value === ""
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
// Web persistence: localStorage (2 MiB budget, safely under the
// ~5 MiB browser quota; quota errors prune + retry in history.js).
const HISTORY_KEY = "scanforge-history-v1";
const HistoryLib = globalThis.ScanForgeHistory || globalThis.PlyForgeHistory;
const historyStore = HistoryLib ? HistoryLib.createHistoryStore({
  budgetBytes: 2 * 1024 * 1024,
  load: async () => localStorage.getItem(HISTORY_KEY),
  save: async (text) => localStorage.setItem(HISTORY_KEY, text),
  clear: async () => localStorage.removeItem(HISTORY_KEY),
}) : { init: async () => [], list: () => [], upsert: async () => {}, clear: async () => {} };
let previewObjectUrls = [];
function releaseResultThumbnails() {
  for (const url of previewObjectUrls) URL.revokeObjectURL(url);
  previewObjectUrls = [];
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
  files.forEach((entry, index) => {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = entry.name;
    name.title = entry.name;
    const desc = document.createElement("span");
    desc.className = entry.ok ? "desc" : "desc bad";
    desc.textContent = displayDescription(entry);
    desc.title = displayDescription(entry);
    const remove = document.createElement("button");
    remove.className = "remove";
    remove.type = "button";
    remove.textContent = "×";
    remove.title = "Remove from list";
    remove.setAttribute("aria-label", `Remove ${entry.name} from list`);
    remove.addEventListener("click", () => {
      files[index].file = null;
      files.splice(index, 1);
      renderFiles();
      refreshConvertEnabled();
    });
    li.append(name, desc, remove);
    els.files.appendChild(li);
  });
}

async function addFiles(fileList) {
  await initPromise; // inspect needs the engine; wait if still loading
  for (const file of fileList) {
    if (files.some((f) => f.name === file.name && f.file.size === file.size)) {
      continue;
    }
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const info = JSON.parse(inspect_any(bytes, file.name));
      const declared = applyDeclaredUnits(info);
      files.push({
        file,
        name: file.name,
        description: descriptionWithUnits(
          `${info.description} · ${humanBytes(file.size)}`,
          declared
        ),
        declared_units: declared,
        ok: true,
      });
    } catch (error) {
      files.push({
        file,
        name: file.name,
        description: String(error),
        ok: false,
      });
    }
  }
  renderFiles();
  refreshConvertEnabled();
}

els.dropzone.addEventListener("click", () => els.fileInput.click());
els.dropzone.addEventListener("keydown", (event) => {
  if (event.key === "Enter" || event.key === " ") {
    event.preventDefault();
    els.fileInput.click();
  }
});
els.fileInput.addEventListener("change", () => addFiles(els.fileInput.files));
for (const eventName of ["dragenter", "dragover"]) {
  els.dropzone.addEventListener(eventName, (event) => {
    event.preventDefault();
    els.dropzone.classList.add("dragging");
  });
}
for (const eventName of ["dragleave", "drop"]) {
  els.dropzone.addEventListener(eventName, (event) => {
    event.preventDefault();
    els.dropzone.classList.remove("dragging");
  });
}
els.dropzone.addEventListener("drop", (event) => {
  addFiles(event.dataTransfer.files);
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

function download(name, bytes, type) {
  const blob = new Blob([bytes], { type });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = name;
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

function renderResults(results) {
  els.results.replaceChildren();
  els.results.hidden = false;
  const converted = results.filter((r) => r.ok).length;
  const failed = results.length - converted;
  const heading = document.createElement("div");
  heading.className = "result";
  const title = document.createElement("strong");
  title.textContent =
    failed === 0
      ? `Done — ${converted} ${appMode === "views" ? "view set(s)" : "converted"} and downloaded.`
      : `Done — ${converted} done, ${failed} failed.`;
  heading.appendChild(title);
  els.results.appendChild(heading);

  for (const result of results) {
    appendOutputLog(
      result.ok
        ? `${appMode === "views" ? "Views" : "Converted"}: ${result.name} — ${result.message}` +
          (result.files && result.files.length > 0
            ? ` Files: ${result.files.join(" · ")}`
            : "")
        : `Failed: ${result.name} — ${result.message}`,
      result.ok ? "ok" : "fail"
    );
    const div = document.createElement("div");
    div.className = "result";
    const status = document.createElement("span");
    status.className = result.ok ? "ok" : "fail";
    status.textContent = result.ok
      ? appMode === "views"
        ? "Views: "
        : "Converted: "
      : "Failed: ";
    const name = document.createElement("span");
    name.textContent = result.name;
    const msg = document.createElement("div");
    msg.className = "msg";
    msg.textContent = result.message;
    div.append(status, name, msg);
    if (result.ok && result.files && result.files.length > 0) {
      const list = document.createElement("div");
      list.className = "files";
      list.textContent =
        (result.destinationLabel ? `${result.destinationLabel}: ` : "") +
        result.files.join("  ·  ");
      div.appendChild(list);
    }
    if (result.ok && result.previews && result.previews.length > 0) {
      const grid = document.createElement("div");
      grid.className = "thumbs";
      for (const preview of result.previews) {
        const figure = document.createElement("figure");
        const img = document.createElement("img");
        img.src = preview.url;
        img.alt = `${preview.name} view`;
        const caption = document.createElement("figcaption");
        caption.textContent = preview.name;
        figure.append(img, caption);
        grid.appendChild(figure);
      }
      div.appendChild(grid);
    }
    els.results.appendChild(div);
  }
}

els.convert.addEventListener("click", async () => {
  converting = true;
  refreshConvertEnabled();
  beginOutputRun(files.filter((f) => f.ok).map((f) => f.name));
  // Let the overlay paint before the (synchronous) wasm work starts.
  await new Promise((resolve) => setTimeout(resolve, 0));
  const results = [];
  const queue = files.filter((f) => f.ok);
  let stageStarted = performance.now();
  let lastStage = "";

  for (let i = 0; i < queue.length; i += 1) {
    const entry = queue[i];
    try {
      const bytes = new Uint8Array(await entry.file.arrayBuffer());
      const onProgress = (stage, done, total, outputBytes) => {
        if (stage !== lastStage) {
          lastStage = stage;
          stageStarted = performance.now();
        }
        const fraction = total > 0 ? Math.min(1, done / total) : 1;
        els.progressBar.style.width = `${(fraction * 100).toFixed(1)}%`;
        const elapsed = (performance.now() - stageStarted) / 1000;
        const rate = elapsed > 0.05 ? done / elapsed : 0;
        const eta =
          rate > 0 && done < total
            ? ` · ETA ${Math.ceil((total - done) / rate)}s`
            : "";
        els.progressText.textContent =
          `[${i + 1}/${queue.length}] ${entry.name} — ${stage} · ` +
          `${(fraction * 100).toFixed(0)}% · ${thousands(done)}/${thousands(total)}` +
          (rate > 0 ? ` · ${thousands(Math.round(rate))}/s` : "") +
          `${eta} · output ${humanBytes(outputBytes)}`;
      };
      if (appMode === "views") {
        const base = entry.name.replace(/\.[^.]+$/, "");
        const result = views_any(
          bytes,
          entry.name,
          base,
          unitsString(),
          selectedViews().join(","),
          [els.fmtPng.checked ? "png" : "", els.fmtDxf.checked ? "dxf" : ""]
            .filter(Boolean)
            .join(","),
          els.sectionHeight.value.trim(),
          Number(els.imageSize.value),
          els.optDimensions.checked,
          reduceString(),
          els.appearance.value,
          els.pointSize.value,
          els.sectionThickness.value.trim(),
          onProgress,
        );
        download(`${base}_views.zip`, result.zip, "application/zip");
        const names = JSON.parse(result.preview_names);
        const previews = names.map((name, index) => {
          const url = URL.createObjectURL(
            new Blob([result.preview(index)], { type: "image/png" })
          );
          previewObjectUrls.push(url);
          return { name, url };
        });
        if (result.free) result.free(); // release WASM allocations
        results.push({ name: entry.name, ok: true, message: result.summary, previews });
        await new Promise((resolve) => setTimeout(resolve, 0));
        continue;
      }
      const result = convert_hub(
        bytes,
        entry.name,
        els.unitsSource.value,
        els.unitsTarget.value,
        els.mode.value,
        els.reduceKind.value,
        els.reduceKind.value ? els.reduceValue.value.trim() : "",
        // Destination package XOR custom formats (core rejects both).
        els.destination.value === "custom" ? "" : els.destination.value,
        els.destination.value === "custom"
          ? selectedCustomFormats().join(",")
          : "",
        els.sampleSpacing.value.trim(),
        onProgress,
      );
      const base = entry.name.replace(/\.[^.]+$/, "");
      download(
        `${result.folder || `${base}_scanforge`}.zip`,
        result.zip,
        "application/zip"
      );
      let summary = {};
      try { summary = JSON.parse(result.summary_json); } catch { summary = {}; }
      results.push({
        name: entry.name,
        ok: true,
        message: result.summary,
        files: summary.files || [],
        destinationLabel:
          summary.destination_label ||
          (summary.format_labels || []).join(", "),
      });
      if (result.free) result.free(); // release WASM allocations
    } catch (error) {
      // One bad file does not stop the batch.
      results.push({ name: entry.name, ok: false, message: String(error) });
    }
    // Yield so the progress bar paints between files.
    await new Promise((resolve) => setTimeout(resolve, 0));
  }

  renderResults(results);
  // Item 2: succeeded files leave the upload box (run is in
  // history); their File references are dropped for GC. Failed
  // files stay loaded for retry.
  clearSucceededFromUpload(
    new Set(results.filter((r) => r.ok).map((r) => r.name)),
    (entry) => entry.name,
    (entry) => { entry.file = null; entry.description = ""; }
  );
  els.fileInput.value = "";
  converting = false;
  finishOutputRun(results.filter((r) => !r.ok).length);
  refreshConvertEnabled();
});

// --- Help modal ------------------------------------------------------------
// One shared content source: the wasm help_topics() export returns a JSON
// string [{id, group, title, body}] from the Rust core. The primary
// Help / ? button opens all topics grouped; each section's ⓘ opens its
// one topic.
// Click/tap ONLY: section ⓘ modals (and Help / ?) open on click or
// finger press — never on hover. They close via Esc, ×, the bottom
// Close button, or clicking the dimmed scrim.
let helpTopics = null;
let helpTopicsPromise = null;
const helpState = { open: false, topicId: null, opener: null };

async function fetchHelpTopicsRaw() {
  await initPromise;
  if (!wasmReady) throw new Error("converter engine not loaded");
  return help_topics();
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
initPromise = (async () => {
  try {
    const wasm = await import("./pkg/scanforge_wasm.js");
    init = wasm.default;
    ({ convert_hub, inspect_any, views_any, help_topics, version } = wasm);
    await init();
    wasmReady = true;
    els.about.textContent =
      `ScanForge ${version()} · © Wade Feltman · Apache 2.0`;
    ensureHelpTopics(); // preload so the first click-open is instant
  } catch (error) {
    wasmFailed = true;
    els.about.textContent =
      "The converter engine failed to load. Check your connection and reload " +
      `the page. (${String(error)})`;
  }
  refreshConvertEnabled();
})();
