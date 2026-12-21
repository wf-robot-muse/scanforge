// PlyForge web frontend.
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

import init, {
  convert_ply,
  inspect_ply,
  views_ply,
  help_topics,
  version,
} from "./pkg/plyforge_wasm.js";

const els = {
  dropzone: document.getElementById("dropzone"),
  fileInput: document.getElementById("file-input"),
  files: document.getElementById("files"),
  unitsSource: document.getElementById("units-source"),
  unitsTarget: document.getElementById("units-target"),
  moreOptions: document.getElementById("more-options"),
  moreToggle: document.getElementById("more-toggle"),
  moreBody: document.getElementById("more-body"),
  mode: document.getElementById("mode"),
  modeField: document.getElementById("mode-field"),
  reduceKind: document.getElementById("reduce-kind"),
  reduceValue: document.getElementById("reduce-value"),
  viewsOptions: document.getElementById("views-options"),
  viewChips: document.getElementById("view-chips"),
  sectionHeight: document.getElementById("section-height"),
  imageSize: document.getElementById("image-size"),
  fmtPng: document.getElementById("fmt-png"),
  fmtDxf: document.getElementById("fmt-dxf"),
  optDimensions: document.getElementById("opt-dimensions"),
  convert: document.getElementById("convert"),
  progressWrap: document.getElementById("progress-wrap"),
  progressBar: document.getElementById("progress-bar"),
  progressText: document.getElementById("progress-text"),
  results: document.getElementById("results"),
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
          ? `Add PLY files to ${verb}`
          : !viewsReady
            ? "Select at least one view and format"
            : appMode === "views"
              ? "Generate Views"
              : "Convert to DXF";
}

// --- Mode (side rail + segmented switch stay in sync) --------------------
function setAppMode(mode) {
  appMode = mode;
  for (const btn of document.querySelectorAll(".mode-btn")) {
    const on = btn.dataset.mode === mode;
    btn.classList.toggle("on", on);
    btn.setAttribute("aria-pressed", String(on));
  }
  els.viewsOptions.hidden = mode !== "views";
  els.modeField.hidden = mode === "views";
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
for (const el of [els.fmtPng, els.fmtDxf, els.sectionHeight]) {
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
  els.files.replaceChildren();
  files.forEach((entry, index) => {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = entry.name;
    name.title = entry.name;
    const desc = document.createElement("span");
    desc.className = entry.ok ? "desc" : "desc bad";
    desc.textContent = entry.description;
    desc.title = entry.description;
    const remove = document.createElement("button");
    remove.className = "remove";
    remove.type = "button";
    remove.textContent = "×";
    remove.title = "Remove from list";
    remove.setAttribute("aria-label", `Remove ${entry.name} from list`);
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
  await initPromise; // inspect needs the engine; wait if still loading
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
  els.results.hidden = true;
  els.progressWrap.hidden = false;
  els.progressBar.style.width = "0%";
  els.progressText.textContent = "Starting…";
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
        const base = entry.name.replace(/\.ply$/i, "");
        const result = views_ply(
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
          onProgress,
        );
        download(`${base}_views.zip`, result.zip, "application/zip");
        const names = JSON.parse(result.preview_names);
        const previews = names.map((name, index) => ({
          name,
          url: URL.createObjectURL(
            new Blob([result.preview(index)], { type: "image/png" })
          ),
        }));
        results.push({ name: entry.name, ok: true, message: result.summary, previews });
        await new Promise((resolve) => setTimeout(resolve, 0));
        continue;
      }
      const result = convert_ply(
        bytes,
        entry.name,
        unitsString(),
        els.mode.value,
        reduceString(),
        onProgress,
      );
      download(entry.name.replace(/\.ply$/i, "") + ".dxf", result.dxf, "application/dxf");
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

// --- Help modal ------------------------------------------------------------
// One shared content source: the wasm help_topics() export returns a JSON
// string [{id, group, title, body}] from the Rust core. The primary
// Help / ? button opens all topics grouped; each section's ⓘ opens its
// one topic. Hover (fine pointer only) opens unpinned — leaving the ⓘ
// and the panel closes it after a short grace period so the pointer can
// travel between them. Click/tap pins it; a pinned modal closes via Esc,
// ×, the bottom Close button, or clicking the dimmed scrim.
let helpTopics = null;
let helpTopicsPromise = null;
const helpState = { open: false, pinned: false, topicId: null, opener: null };
let helpCloseTimer = null;
const fineHover = window.matchMedia("(hover: hover) and (pointer: fine)");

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

function cancelHelpClose() {
  if (helpCloseTimer) {
    clearTimeout(helpCloseTimer);
    helpCloseTimer = null;
  }
}

function scheduleHelpClose() {
  cancelHelpClose();
  helpCloseTimer = setTimeout(() => {
    if (helpState.open && !helpState.pinned) closeHelp();
  }, 300);
}

function openHelp(topicId, pinned, opener) {
  cancelHelpClose();
  // Hover never replaces a pinned modal.
  if (helpState.open && helpState.pinned && !pinned) return;
  helpState.open = true;
  helpState.topicId = topicId;
  if (pinned) {
    helpState.pinned = true;
    if (opener) helpState.opener = opener;
  }
  els.helpModal.hidden = false;
  els.helpModal.classList.toggle("pinned", helpState.pinned);
  els.helpPanel.setAttribute("aria-modal", String(helpState.pinned));
  renderHelp();
  ensureHelpTopics();
  if (pinned && !els.helpPanel.contains(document.activeElement)) {
    els.helpX.focus();
  }
}

function closeHelp() {
  if (!helpState.open) return;
  cancelHelpClose();
  const { pinned, opener } = helpState;
  helpState.open = false;
  helpState.pinned = false;
  helpState.topicId = null;
  helpState.opener = null;
  els.helpModal.hidden = true;
  els.helpModal.classList.remove("pinned");
  if (pinned && opener && els.helpPanel.contains(document.activeElement)) {
    opener.focus();
  }
}

for (const btn of document.querySelectorAll("[data-help]")) {
  const topicId = btn.dataset.help;
  btn.addEventListener("mouseenter", () => {
    if (fineHover.matches) openHelp(topicId, false, btn);
  });
  btn.addEventListener("mouseleave", () => {
    if (helpState.open && !helpState.pinned && helpState.topicId === topicId) {
      scheduleHelpClose();
    }
  });
  btn.addEventListener("click", () => openHelp(topicId, true, btn));
}
els.helpPanel.addEventListener("mouseenter", cancelHelpClose);
els.helpPanel.addEventListener("mouseleave", () => {
  if (helpState.open && !helpState.pinned) scheduleHelpClose();
});
els.helpScrim.addEventListener("click", closeHelp);
document.addEventListener("click", (event) => {
  // Unpinned (hover) modal: the scrim lets clicks through, so a click
  // anywhere outside the panel and the ⓘ buttons closes it.
  if (!helpState.open || helpState.pinned) return;
  if (els.helpPanel.contains(event.target)) return;
  if (event.target.closest && event.target.closest("[data-help]")) return;
  closeHelp();
});
document.addEventListener("keydown", (event) => {
  if (event.key === "Escape" && helpState.open) closeHelp();
});
els.helpX.addEventListener("click", closeHelp);
els.helpClose.addEventListener("click", closeHelp);
for (const btn of [els.railHelp, els.helpBtn]) {
  btn.addEventListener("click", () => openHelp(null, true, btn));
}

// --- Startup ---------------------------------------------------------------
initPromise = (async () => {
  try {
    await init();
    wasmReady = true;
    els.about.textContent =
      `PlyForge ${version()} · © Wade Feltman · Apache 2.0`;
    ensureHelpTopics(); // preload so hover-open is instant
  } catch (error) {
    wasmFailed = true;
    els.about.textContent =
      "The converter engine failed to load. Check your connection and reload " +
      `the page. (${String(error)})`;
  }
  refreshConvertEnabled();
})();
