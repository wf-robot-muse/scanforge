// PlyForge desktop GUI frontend (Tauri webview).
//
// Clean single window: drop zone / file list with detected type, options
// (units source->target, mode, reduce, output), Convert disabled until
// files are chosen AND units are declared, progress bar with numbers,
// results with details expanders, shared help text.
//
// Input-security rule: every string that came from a file, a path, or
// the engine is inserted with textContent — never innerHTML.

"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const els = {
  dropzone: document.getElementById("dropzone"),
  files: document.getElementById("files"),
  unitsSource: document.getElementById("units-source"),
  unitsTarget: document.getElementById("units-target"),
  mode: document.getElementById("mode"),
  reduceKind: document.getElementById("reduce-kind"),
  reduceValue: document.getElementById("reduce-value"),
  outputDir: document.getElementById("output-dir"),
  outputBrowse: document.getElementById("output-browse"),
  restart: document.getElementById("restart"),
  convert: document.getElementById("convert"),
  cancel: document.getElementById("cancel"),
  progressWrap: document.getElementById("progress-wrap"),
  progressBar: document.getElementById("progress-bar"),
  progressText: document.getElementById("progress-text"),
  results: document.getElementById("results"),
  helpBtn: document.getElementById("help-btn"),
  helpDialog: document.getElementById("help-dialog"),
  helpText: document.getElementById("help-text"),
  helpClose: document.getElementById("help-close"),
  about: document.getElementById("about"),
};

// File list state: [{path, name, description, ok}]
let files = [];
let converting = false;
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

function refreshConvertEnabled() {
  const ready =
    !converting &&
    files.some((f) => f.ok) &&
    els.unitsSource.value !== "";
  els.convert.disabled = !ready;
  els.convert.textContent =
    els.unitsSource.value === ""
      ? "Select units to convert"
      : files.length === 0
        ? "Add PLY files to convert"
        : "Convert to DXF";
}

function renderFiles() {
  els.files.replaceChildren();
  files.forEach((file, index) => {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = file.name;
    const desc = document.createElement("span");
    desc.className = file.ok ? "desc" : "desc bad";
    desc.textContent = file.description;
    const remove = document.createElement("button");
    remove.className = "remove";
    remove.type = "button";
    remove.textContent = "×";
    remove.title = "Remove from list";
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
      files.push({ path, name: info.name, description: info.description, ok: true });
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
      filters: [{ name: "PLY files", extensions: ["ply"] }],
    },
  });
  if (Array.isArray(selected)) await addPaths(selected);
  else if (typeof selected === "string") await addPaths([selected]);
}

els.dropzone.addEventListener("click", pickFiles);
els.dropzone.addEventListener("keydown", (event) => {
  if (event.key === "Enter" || event.key === " ") pickFiles();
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
els.unitsSource.addEventListener("change", refreshConvertEnabled);
els.reduceKind.addEventListener("change", () => {
  els.reduceValue.disabled = els.reduceKind.value === "";
  els.reduceValue.placeholder =
    els.reduceKind.value === "percent" ? "25" : "500000";
});

function unitsString() {
  const source = els.unitsSource.value;
  const target = els.unitsTarget.value;
  if (!source) return "";
  return target && target !== source ? `${source}:${target}` : source;
}

function reduceString() {
  const kind = els.reduceKind.value;
  const value = els.reduceValue.value.trim();
  if (!kind || !value) return "";
  return kind === "percent" ? `${value}%` : value;
}

// --- Progress ------------------------------------------------------------
listen("plyforge-progress", (event) => {
  const p = event.payload;
  const stageKey = `${p.file_index}:${p.stage}`;
  if (stageKey !== lastStageKey) {
    lastStageKey = stageKey;
    stageStarted = performance.now();
  }
  const fraction = p.total > 0 ? Math.min(1, p.done / p.total) : 1;
  els.progressWrap.style.display = "block";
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
  els.results.style.display = "block";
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
  els.convert.style.display = "none";
  els.cancel.style.display = "block";
  els.results.style.display = "none";
  els.progressWrap.style.display = "block";
  els.progressBar.style.width = "0%";
  els.progressText.textContent = "Starting…";
  lastStageKey = "";
  try {
    const batch = await invoke("convert_files", {
      request: {
        paths: files.filter((f) => f.ok).map((f) => f.path),
        output_dir: els.outputDir.value.trim() || null,
        units: unitsString(),
        mode: els.mode.value,
        reduce: reduceString(),
        restart: els.restart.checked,
      },
    });
    renderResults(batch);
  } catch (error) {
    renderResults({
      converted: 0,
      failed: 1,
      results: [
        { input: "", output: "", ok: false, message: String(error), notes: [] },
      ],
    });
  } finally {
    converting = false;
    els.convert.style.display = "block";
    els.cancel.style.display = "none";
    refreshConvertEnabled();
  }
});

els.cancel.addEventListener("click", async () => {
  await invoke("cancel_conversion");
  els.progressText.textContent =
    "Cancelling… progress is checkpointed; converting again resumes.";
});

// --- Help / About ----------------------------------------------------------
els.helpBtn.addEventListener("click", async () => {
  els.helpText.textContent = await invoke("help_text");
  els.helpDialog.showModal();
});
els.helpClose.addEventListener("click", () => els.helpDialog.close());

(async () => {
  const version = await invoke("version");
  els.about.textContent =
    `PlyForge ${version} · © Wade Feltman · Apache License 2.0 · ` +
    "DXF output for AutoCAD; geometry and true color preserved.";
  refreshConvertEnabled();
})();
