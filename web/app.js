// PlyForge web frontend.
//
// Same clean single window as the desktop GUI, powered by the same Rust
// engine compiled to WebAssembly (pkg/, built by wasm-pack in CI). Files
// are read locally and converted in this tab — nothing is uploaded.
// The one desktop-only feature is checkpoint/resume; the page says so.
//
// Input-security rule: file names and engine messages are inserted with
// textContent — never innerHTML.

import init, {
  convert_ply,
  inspect_ply,
  help_text,
  version,
} from "./pkg/plyforge_wasm.js";

const els = {
  dropzone: document.getElementById("dropzone"),
  fileInput: document.getElementById("file-input"),
  files: document.getElementById("files"),
  unitsSource: document.getElementById("units-source"),
  unitsTarget: document.getElementById("units-target"),
  mode: document.getElementById("mode"),
  reduceKind: document.getElementById("reduce-kind"),
  reduceValue: document.getElementById("reduce-value"),
  convert: document.getElementById("convert"),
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

// File list state: [{file, name, description, ok}]
let files = [];
let converting = false;
let wasmReady = false;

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
    wasmReady &&
    !converting &&
    files.some((f) => f.ok) &&
    els.unitsSource.value !== "";
  els.convert.disabled = !ready;
  els.convert.textContent = !wasmReady
    ? "Loading converter…"
    : els.unitsSource.value === ""
      ? "Select units to convert"
      : files.length === 0
        ? "Add PLY files to convert"
        : "Convert to DXF";
}

function renderFiles() {
  els.files.replaceChildren();
  files.forEach((entry, index) => {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = entry.name;
    const desc = document.createElement("span");
    desc.className = entry.ok ? "desc" : "desc bad";
    desc.textContent = entry.description;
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

async function addFiles(fileList) {
  for (const file of fileList) {
    if (files.some((f) => f.name === file.name && f.file.size === file.size)) {
      continue;
    }
    try {
      const bytes = new Uint8Array(await file.arrayBuffer());
      const info = JSON.parse(inspect_ply(bytes, file.name));
      files.push({
        file,
        name: file.name,
        description: `${info.description} · ${humanBytes(file.size)}`,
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
  if (event.key === "Enter" || event.key === " ") els.fileInput.click();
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

function downloadDxf(name, bytes) {
  const blob = new Blob([bytes], { type: "application/dxf" });
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = name.replace(/\.ply$/i, "") + ".dxf";
  document.body.appendChild(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 10_000);
}

function renderResults(results) {
  els.results.replaceChildren();
  els.results.style.display = "block";
  const converted = results.filter((r) => r.ok).length;
  const failed = results.length - converted;
  const heading = document.createElement("div");
  heading.className = "result";
  const title = document.createElement("strong");
  title.textContent =
    failed === 0
      ? `Done — ${converted} converted and downloaded.`
      : `Done — ${converted} converted, ${failed} failed.`;
  heading.appendChild(title);
  els.results.appendChild(heading);

  for (const result of results) {
    const div = document.createElement("div");
    div.className = "result";
    const status = document.createElement("span");
    status.className = result.ok ? "ok" : "fail";
    status.textContent = result.ok ? "Converted: " : "Failed: ";
    const name = document.createElement("span");
    name.textContent = result.name;
    const msg = document.createElement("div");
    msg.className = "msg";
    msg.textContent = result.message;
    div.append(status, name, msg);
    els.results.appendChild(div);
  }
}

els.convert.addEventListener("click", async () => {
  converting = true;
  refreshConvertEnabled();
  els.results.style.display = "none";
  els.progressWrap.style.display = "block";
  const results = [];
  const queue = files.filter((f) => f.ok);
  let stageStarted = performance.now();
  let lastStage = "";

  for (let i = 0; i < queue.length; i += 1) {
    const entry = queue[i];
    try {
      const bytes = new Uint8Array(await entry.file.arrayBuffer());
      const result = convert_ply(
        bytes,
        entry.name,
        unitsString(),
        els.mode.value,
        reduceString(),
        (stage, done, total, outputBytes) => {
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
        },
      );
      downloadDxf(entry.name, result.dxf);
      results.push({ name: entry.name, ok: true, message: result.summary });
    } catch (error) {
      // One bad file does not stop the batch.
      results.push({ name: entry.name, ok: false, message: String(error) });
    }
    // Yield so the progress bar paints between files.
    await new Promise((resolve) => setTimeout(resolve, 0));
  }

  renderResults(results);
  converting = false;
  refreshConvertEnabled();
});

els.helpBtn.addEventListener("click", () => {
  els.helpText.textContent =
    help_text() +
    `\nABOUT:\n    PlyForge ${version()} — © Wade Feltman. Licensed under the Apache License, Version 2.0.\n`;
  els.helpDialog.showModal();
});
els.helpClose.addEventListener("click", () => els.helpDialog.close());

(async () => {
  try {
    await init();
    wasmReady = true;
    els.about.textContent =
      `PlyForge ${version()} · © Wade Feltman · Apache License 2.0 · ` +
      "Files convert locally in your browser — nothing is uploaded.";
  } catch (error) {
    els.about.textContent =
      "The converter engine failed to load. Check your connection and reload " +
      `the page. (${String(error)})`;
  }
  refreshConvertEnabled();
})();
