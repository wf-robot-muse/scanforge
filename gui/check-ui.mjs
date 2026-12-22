// ScanForge UI contract checks (v0.5.0): lightweight static assertions
// over the GUI + web frontends. Run from the repo root:
//
//     node gui/check-ui.mjs
//
// Covers: click/tap-only section help (no hover-open handlers), the
// progress/output overlay (progress + log + results inside it, never
// appended at the bottom of the main view; persistent Output button;
// Clear), and declared-units surfacing. Exits non-zero on failure.

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(join(root, rel), "utf8");

let failures = 0;
function check(label, condition) {
  if (condition) {
    console.log(`ok - ${label}`);
  } else {
    failures += 1;
    console.error(`FAIL - ${label}`);
  }
}

for (const side of ["gui", "web"]) {
  const html = read(`${side}/index.html`);
  const js = read(`${side}/app.js`);
  const css = read(`${side}/style.css`);

  // CI contract markers.
  for (const id of ["output-overlay", "output-button", "output-clear"]) {
    check(`${side}: index.html has #${id}`, html.includes(`id="${id}"`));
  }
  check(`${side}: app.js has no hover-open handler`, !js.includes("mouse" + "enter"));
  check(`${side}: app.js has no hover-close handler`, !js.includes("mouse" + "leave"));

  // Help opens on click only.
  check(
    `${side}: info buttons open help on click`,
    js.includes('btn.addEventListener("click", () => openHelp(btn.dataset.help, btn))')
  );

  // Overlay structure: progress, log, and results live inside the
  // overlay, and none of them remain in the main view.
  const overlayStart = html.indexOf('id="output-overlay"');
  const mainEnd = html.indexOf("</main>");
  check(`${side}: overlay is outside <main>`, overlayStart > mainEnd);
  for (const id of ["progress-wrap", "output-log", "results", "output-clear"]) {
    check(
      `${side}: #${id} is inside the overlay`,
      html.indexOf(`id="${id}"`) > overlayStart
    );
  }
  const main = html.slice(html.indexOf("<main>"), mainEnd);
  check(`${side}: no progress/results at bottom of main view`,
    !main.includes('id="progress-wrap"') && !main.includes('id="results"'));
  check(`${side}: persistent Output button in main view`,
    main.includes('id="output-button"'));

  // Overlay behavior wiring.
  for (const needle of [
    "beginOutputRun(",
    "finishOutputRun(",
    "appendOutputLog(",
    'els.outputClear.addEventListener("click", clearOutput)',
    'els.outputScrim.addEventListener("click", closeOutput)',
    "setOutputState(\"running\"",
  ]) {
    check(`${side}: app.js wires ${needle}`, js.includes(needle));
  }
  check(`${side}: clear during run keeps progress (guarded by converting)`,
    js.includes("converting && currentRun"));
  check(`${side}: overlay styled responsively`,
    css.includes(".output-overlay") && css.includes("calc(100vw - 2rem)"));

  // Declared units: surfaced + prepopulated, output left as "Same".
  check(`${side}: app.js reads declared_units`, js.includes("info.declared_units"));
  check(`${side}: app.js prepopulates Units in file`,
    js.includes("els.unitsSource.value = code"));
  check(`${side}: app.js shows units from file in metadata`,
    js.includes("(from file)"));
}


// --- Output history (v0.5.0) ---------------------------------------------
check("history.js identical in gui and web",
  read("gui/history.js") === read("web/history.js"));
for (const side of ["gui", "web"]) {
  const html = read(`${side}/index.html`);
  const js = read(`${side}/app.js`);
  const css = read(`${side}/style.css`);
  for (const id of ["history-list", "history-empty", "history-detail", "history-layout"]) {
    check(`${side}: index.html has #${id}`, html.includes(`id="${id}"`));
  }
  check(`${side}: history.js loaded before app.js`,
    html.indexOf("history.js") < html.indexOf("app.js"));
  check(`${side}: Clear history button`, html.includes("Clear history"));
  for (const needle of [
    "createHistoryStore", "initHistory()", "renderHistoryList()",
    "renderHistoryDetail()", "selectRun(", "persistRun(currentRun)",
    "clearSucceededFromUpload(", "declaredUnitsApplied = false",
    "historyStore.clear()",
  ]) {
    check(`${side}: app.js wires ${needle}`, js.includes(needle));
  }
  check(`${side}: history layout responsive`,
    css.includes(".history-layout") && css.includes("grid-template-columns"));
  check(`${side}: history rendered as text (no innerHTML)`,
    !js.includes(".innerHTML =") && !js.includes(".innerHTML="));
}
check("gui: history persisted via Tauri commands",
  read("gui/app.js").includes('invoke("history_load")') &&
  read("gui/app.js").includes('invoke("history_save"') &&
  read("src-tauri/src/lib.rs").includes("fn history_save"));
check("web: history persisted in localStorage",
  read("web/app.js").includes("localStorage.setItem(HISTORY_KEY"));
check("web: memory release hooks (revoke + wasm free + file drop)",
  read("web/app.js").includes("URL.revokeObjectURL") &&
  read("web/app.js").includes("result.free()") &&
  read("web/app.js").includes("entry.file = null"));

// History store logic, executed for real in a vm sandbox.
{
  const sandbox = {};
  vm.createContext(sandbox);
  vm.runInContext(read("gui/history.js"), sandbox);
  const H = sandbox.ScanForgeHistory;
  const entry = (id, startedAt, extra = {}) => ({
    id, task: "convert", fileName: `${id}.ply`, startedAt,
    status: "done", durationMs: 1200,
    log: [{ text: `log ${id}`, kind: "ok" }], ...extra,
  });
  check("history: corrupt data parses to empty",
    H.parseHistory("{nope", 100000).length === 0 &&
    H.parseHistory('{"x":1}', 100000).length === 0 &&
    H.parseHistory(null, 100000).length === 0);
  const parsed = H.parseHistory(JSON.stringify([
    entry("a", 1000), entry("b", 2000, { status: "running" }),
    { id: "bad", task: "nope", startedAt: 3000 },
    entry("a", 4000),
  ]), 100000);
  check("history: schema validation + dedupe + newest first",
    parsed.length === 2 && parsed[0].id === "b" && parsed[1].id === "a");
  check("history: interrupted running run relabeled failed",
    parsed[0].status === "failed");
  const many = Array.from({ length: 600 }, (_, i) => entry(`e${i}`, i + 1));
  check("history: entry-count cap", H.pruneEntries(many, 10 ** 9).length === H.MAX_ENTRIES);
  const big = Array.from({ length: 50 }, (_, i) =>
    entry(`b${i}`, i + 1, { log: [{ text: "x".repeat(5000), kind: "" }] }));
  const pruned = H.pruneEntries(big, 20000);
  check("history: size-budget pruning oldest first",
    pruned.length < 50 && pruned[0].id === "b49" &&
    H.serializeHistory(big, 20000).length <= 20000 + 6000);
  check("history: log caps enforced",
    H.sanitizeEntry(entry("c", 1, {
      log: Array.from({ length: 500 }, () => ({ text: "y".repeat(1000), kind: "bogus" })),
    })).log.every((l) => l.kind === "") &&
    H.sanitizeEntry(entry("c", 1, {
      log: Array.from({ length: 500 }, () => ({ text: "y".repeat(1000), kind: "" })),
    })).log.reduce((n, l) => n + l.text.length, 0) <= H.MAX_LOG_CHARS);

  // Store: persist/load round-trip, quota prune+retry, clear.
  let saved = null;
  let failSaves = 0;
  const store = H.createHistoryStore({
    budgetBytes: 100000,
    load: async () => saved,
    save: async (text) => {
      if (failSaves > 0) { failSaves -= 1; throw new Error("quota"); }
      saved = text;
    },
    clear: async () => { saved = null; },
  });
  await store.init();
  await store.upsert(entry("r1", 1000));
  await store.upsert(entry("r2", 2000));
  check("history store: upsert persists newest first",
    JSON.parse(saved)[0].id === "r2" && store.list().length === 2);
  failSaves = 1; // first save throws quota; prune-half + retry succeeds
  await store.upsert(entry("r3", 3000));
  check("history store: quota failure prunes and retries once",
    saved !== null && store.list().length >= 1);
  const store2 = H.createHistoryStore({
    budgetBytes: 100000,
    load: async () => saved,
    save: async (t) => { saved = t; },
    clear: async () => { saved = null; },
  });
  check("history store: reload across restarts",
    (await store2.init()).length === store.list().length);
  await store2.clear();
  check("history store: clear wipes persisted + list",
    saved === null && store2.list().length === 0);
}

// --- Stage B: destination package + hub inputs --------------------------
for (const side of ["gui", "web"]) {
  const html = read(`${side}/index.html`);
  const js = read(`${side}/app.js`);
  const css = read(`${side}/style.css`);
  for (const id of ["destination-card", "destination", "custom-formats",
                    "custom-formats-hint", "package-preview"]) {
    check(`${side}: index.html has #${id}`, html.includes(`id="${id}"`));
  }
  check(`${side}: destination card between File and Units cards`,
    html.indexOf('id="file-label"') < html.indexOf('id="destination-card"') &&
    html.indexOf('id="destination-card"') < html.indexOf('id="units-label"'));
  check(`${side}: destination help button`,
    html.includes('data-help="destination"'));
  for (const value of ["autocad", "recap", "3dsmax", "custom"]) {
    check(`${side}: destination option ${value}`,
      html.includes(`<option value="${value}"`));
  }
  check(`${side}: AutoCAD is the default destination`,
    html.includes('<option value="autocad" selected>AutoCAD</option>'));
  for (const value of ["dxf", "obj", "glb", "e57", "las"]) {
    check(`${side}: custom format checkbox ${value}`,
      html.includes(`class="custom-format" value="${value}"`));
  }
  check(`${side}: dropzone lists hub inputs`,
    html.includes("Drop .ply, .obj, .e57, .las, .laz, or .glb files here"));
  check(`${side}: convert button label is Convert (not Convert to DXF)`,
    !html.includes("Convert to DXF") && !js.includes("Convert to DXF") &&
    js.includes(': "Convert";'));
  for (const needle of [
    "updatePackagePreview()", "selectedCustomFormats()",
    "destinationReady()", "scanforge-report.txt",
    'els.destinationCard.hidden = mode === "views"',
    'els.destination.addEventListener("change"',
    'els.customFormats.addEventListener("change"',
  ]) {
    check(`${side}: app.js wires ${needle}`, js.includes(needle));
  }
  check(`${side}: package preview styled muted`,
    css.includes(".package-preview") && css.includes("color: var(--muted)"));
}
check("gui: dialog filter lists hub inputs",
  read("gui/app.js").includes(
    'extensions: ["ply", "obj", "e57", "las", "laz", "glb"]'));
check("gui: convert request sends destination XOR formats",
  read("gui/app.js").includes('els.destination.value === "custom" ? null : els.destination.value') &&
  read("gui/app.js").includes("selectedCustomFormats().join(",")"));
check("web: file input accepts hub inputs",
  read("web/index.html").includes('accept=".ply,.obj,.e57,.las,.laz,.glb"'));
check("web: hub WASM exports destructured + called",
  read("web/app.js").includes("convert_hub, inspect_any") &&
  read("web/app.js").includes("inspect_any(bytes, file.name)") &&
  read("web/app.js").includes("convert_hub("));
check("web: download ZIP named <name>_scanforge.zip",
  read("web/app.js").includes("`${base}_scanforge`") &&
  read("web/app.js").includes("result.folder"));
check("core: destination help topic exists",
  read("crates/scanforge-core/src/help.rs").includes('id: "destination"'));
check("tauri: convert request has destination + formats",
  read("src-tauri/src/lib.rs").includes("destination: Option<String>") &&
  read("src-tauri/src/lib.rs").includes("formats: Option<String>"));
check("wasm: inspect_any + convert_hub exported",
  read("crates/scanforge-wasm/src/lib.rs").includes("pub fn inspect_any") &&
  read("crates/scanforge-wasm/src/lib.rs").includes("pub fn convert_hub"));

// Rust inspect surfaces.
const tauri = read("src-tauri/src/lib.rs");
check("tauri: inspect returns declared_units",
  tauri.includes("declared_units: Option<String>") &&
    tauri.includes("info.declared_units"));
const wasm = read("crates/scanforge-wasm/src/lib.rs");
check("wasm: inspect returns declared_units",
  wasm.includes('\\"declared_units\\":') && wasm.includes("info.declared_units"));


// --- Item #7: views for all formats --------------------------------------
for (const side of ["gui", "web"]) {
  const html = read(`${side}/index.html`);
  const js = read(`${side}/app.js`);
  for (const id of ["appearance", "point-size", "section-thickness"]) {
    check(`${side}: index.html has #${id}`, html.includes(`id="${id}"`));
  }
  for (const [value, label] of [
    ["color", "Color / texture (as in file)"],
    ["plain", "Plain shading"],
    ["line", "Linework only"],
    ["auto", "Auto (by density)"],
    ["declared", "From file (declared)"],
  ]) {
    check(`${side}: option ${value} labeled "${label}"`,
      html.includes(`<option value="${value}">${label}</option>`) ||
      html.includes(`<option value="${value}" selected>${label}</option>`));
  }
  for (const topic of ["views-appearance", "views-point-size"]) {
    check(`${side}: info button for ${topic}`,
      html.includes(`data-help="${topic}"`));
    check(`core: help topic ${topic} exists`,
      read("crates/scanforge-core/src/help.rs").includes(`id: "${topic}"`));
  }
  for (const needle of [
    "displayDescription(file)",
    "units: not declared — choose below",
    "views: ${render}",
    'source === "declared"',
  ]) {
    check(`${side}: app.js wires ${needle}`, js.includes(needle));
  }
  check(`${side}: no PLY-only views wording`,
    !html.includes("PLY files only") && !js.includes("PLY files only"));
}
check("gui: views request sends appearance/point_size/section_thickness",
  read("gui/app.js").includes("appearance: els.appearance.value") &&
  read("gui/app.js").includes("point_size: els.pointSize.value") &&
  read("gui/app.js").includes("section_thickness: els.sectionThickness.value.trim()"));
check("web: views_any destructured + called with new options",
  read("web/app.js").includes("views_any") &&
  !read("web/app.js").includes("views_ply") &&
  read("web/app.js").includes("els.appearance.value") &&
  read("web/app.js").includes("els.pointSize.value") &&
  read("web/app.js").includes("els.sectionThickness.value.trim()"));
check("wasm: views_any exported",
  read("crates/scanforge-wasm/src/lib.rs").includes("pub fn views_any"));
for (const side of ["gui", "web"]) {
  const html = read(`${side}/index.html`);
  const js = read(`${side}/app.js`);
  check(`${side}: sample-spacing control defaults to 5mm`,
    html.includes('id="sample-spacing"') && html.includes('value="5mm"') &&
    html.includes('data-help="sample-spacing"'));
  check(`${side}: sample spacing wired + hidden in Views mode`,
    js.includes("els.sampleSpacing.value.trim()") &&
    js.includes('els.sampleField.hidden = mode === "views"'));
}
check("core: help topic sample-spacing exists",
  read("crates/scanforge-core/src/help.rs").includes('id: "sample-spacing"'));
check("gui: convert request sends sample_spacing",
  read("gui/app.js").includes("sample_spacing: els.sampleSpacing.value.trim()"));
check("cli: sample-spacing switch documented",
  read("crates/scanforge-cli/src/lib.rs").includes("--sample-spacing"));
check("cli: views switches documented",
  read("crates/scanforge-cli/src/lib.rs").includes("--appearance") &&
  read("crates/scanforge-cli/src/lib.rs").includes("--point-size") &&
  read("crates/scanforge-cli/src/lib.rs").includes("--section-thickness"));

if (failures > 0) {
  console.error(`\n${failures} UI contract check(s) failed.`);
  process.exit(1);
}
console.log("\nAll UI contract checks passed.");
