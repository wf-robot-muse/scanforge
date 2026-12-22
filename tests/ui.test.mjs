// Executed UI tests (v1.0.1, Wade's full-unit-testing directive):
// load the real gui/ and web/ frontends in jsdom, simulate real clicks
// on the primary Help buttons and every section info button, and assert
// the modal opens with the right topic, renders content, and closes.
// Includes the v1.0.0 regression scenario: a stale cached pre-rename
// history.js (PlyForgeHistory global) must not kill the UI.
//
// Run: npm run test:ui   (needs jsdom devDependency)
import { JSDOM } from "jsdom";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const read = (rel) => readFileSync(join(root, rel), "utf8");

// Topic ids/titles mirror crates/scanforge-core/src/help.rs.
const TOPICS = [
  ["convert", "Convert"], ["views", "Views"],
  ["destination", "Destination / package"], ["file", "File / type"],
  ["units", "Units in file / output units"], ["reduce", "Reduce"],
  ["output", "Output folder"], ["resume", "Resume / restart"],
  ["views-which", "Views: which views"], ["views-format", "Views: formats"],
  ["views-section", "Views: section cut"], ["views-size", "Views: image size"],
  ["views-dimensions", "Views: scale + dimensions"], ["progress", "Progress"],
  ["output-history", "Output history"], ["errors", "Errors"],
  ["cli", "All switches"], ["examples", "Examples"], ["about", "Version / license"],
].map(([id, title]) => ({ id, group: "Help", title, body: `Body of ${id}.` }));
const TOPICS_JSON = JSON.stringify(TOPICS);
const titleOf = Object.fromEntries(TOPICS.map((t) => [t.id, t.title]));

let failures = 0;
function check(label, cond) {
  if (cond) console.log(`ok - ${label}`);
  else { failures += 1; console.error(`FAIL - ${label}`); }
}
const tick = () => new Promise((r) => setTimeout(r, 30));

async function loadSide(side, { staleHistory = false } = {}) {
  const dom = new JSDOM(read(`${side}/index.html`), {
    url: "https://example.test/", runScripts: "outside-only", pretendToBeVisual: true,
  });
  const w = dom.window;
  // Stage B stubs: inspect (metadata + declared units; LAZ throws the
  // remedy), dialog queue, and convert_files capture.
  w.__invokeCalls = [];
  w.__dialogQueue = [["/tmp/house.e57"], ["/tmp/scan.laz"]];
  const inspectStub = (name) => {
    if (/\.laz$/i.test(name)) {
      throw "LAZ is compressed LAS; decompress it to .las first (e.g. laszip) and add the .las file.";
    }
    return {
      name, description: "E57 · 1,234 points · 2.0 × 3.0 × 1.0",
      declared_units: "m", declared_units_name: "meters",
    };
  };
  w.__TAURI__ = {
    core: { invoke: async (cmd, args) => {
      w.__invokeCalls.push([cmd, args]);
      if (cmd === "help_topics") return TOPICS_JSON;
      if (cmd === "version") return "1.0.1";
      if (cmd === "history_load") return "[]";
      if (cmd === "plugin:dialog|open") return w.__dialogQueue.shift() || null;
      if (cmd === "inspect") return inspectStub(args.path.split("/").pop());
      if (cmd === "convert_files") return {
        converted: 1, failed: 0,
        results: [{
          input: args.request.paths[0], output: "/tmp/house_scanforge",
          ok: true, message: "E57: 1,234 vertices in.",
          notes: [], folder: "/tmp/house_scanforge",
          files: ["house.e57", "scanforge-report.txt"],
          destination: null, destination_label: null,
          formats: ["e57"], format_labels: ["E57"],
        }],
      };
      return null;
    } },
    event: { listen: async () => () => {} },
  };
  let history = read(`${side}/history.js`);
  if (staleHistory) {
    // Simulate the pre-rename cached file: only PlyForgeHistory global.
    history = history.replaceAll("ScanForgeHistory", "PlyForgeHistory");
  }
  w.eval(history);
  let js = read(`${side}/app.js`);
  if (side === "web") {
    // Stub the dynamic WASM import with the same exports.
    js = js.replace('await import("./pkg/scanforge_wasm.js")',
      `await Promise.resolve({ default: async () => {},
        convert_hub: (...args) => {
          globalThis.__convertHubArgs = args;
          return {
            zip: new Uint8Array([1, 2, 3]),
            summary: "Converted house.e57 -> house_scanforge (E57)",
            summary_json: JSON.stringify({
              folder: "house_scanforge",
              files: ["house.e57", "scanforge-report.txt"],
              destination: null, destination_label: null,
              formats: ["e57"], format_labels: ["E57"],
            }),
            folder: "house_scanforge", destination: "", formats: "e57",
            free: () => {},
          };
        },
        inspect_any: (bytes, label) => {
          if (/\.laz$/i.test(label)) {
            throw "LAZ is compressed LAS; decompress it to .las first (e.g. laszip) and add the .las file.";
          }
          return JSON.stringify({
            name: label,
            description: "E57 · 1,234 points · 2.0 × 3.0 × 1.0",
            declared_units: "m", declared_units_name: "meters",
          });
        },
        views_ply: () => {},
        help_topics: () => ${JSON.stringify(TOPICS_JSON)}, version: () => "1.0.1" })`);
    // jsdom has no blob URLs / downloads: capture the ZIP name instead.
    w.URL.createObjectURL = () => "blob:stub";
    w.URL.revokeObjectURL = () => {};
    w.HTMLAnchorElement.prototype.click = function () {
      w.__downloadName = this.download;
    };
  }
  w.eval(js);
  await tick();
  return w;
}

for (const side of ["gui", "web"]) {
  for (const staleHistory of [false, true]) {
    const tag = `${side}${staleHistory ? " (stale cached history.js)" : ""}`;
    const w = await loadSide(side, { staleHistory });
    const d = w.document;
    const modal = d.getElementById("help-modal");
    check(`${tag}: help modal starts hidden`, modal.hidden === true);
    // v1.1.0 regression: malformed nesting put help-modal inside the
    // hidden output-overlay; handlers fired but panel rendered 0x0.
    check(`${tag}: help modal is a direct child of body`,
      modal.parentElement === d.body &&
      !d.getElementById("output-overlay").contains(modal));

    // Primary help: rail button opens ALL topics.
    d.getElementById("rail-help").click(); await tick();
    check(`${tag}: rail Help opens modal`, modal.hidden === false);
    check(`${tag}: rail Help shows all topics`,
      TOPICS.every((t) => d.getElementById("help-body").textContent.includes(t.title)));
    d.getElementById("help-close").click(); await tick();
    check(`${tag}: Close button closes modal`, modal.hidden === true);

    // Primary help: top-bar ? button.
    d.getElementById("help-btn").click(); await tick();
    check(`${tag}: top-bar ? opens modal`, modal.hidden === false);
    d.getElementById("help-x").click(); await tick();
    check(`${tag}: x closes modal`, modal.hidden === true);

    // Every section info button opens its own topic.
    const infos = [...d.querySelectorAll("[data-help]")];
    check(`${tag}: section info buttons present`, infos.length >= 10);
    for (const btn of infos) {
      btn.click(); await tick();
      const id = btn.dataset.help;
      check(`${tag}: info[${id}] opens "${titleOf[id]}"`,
        modal.hidden === false &&
        d.getElementById("help-title").textContent === titleOf[id] &&
        d.getElementById("help-body").textContent.includes(`Body of ${id}.`));
      d.dispatchEvent(new w.KeyboardEvent("keydown", { key: "Escape" }));
      await tick();
      check(`${tag}: Esc closes info[${id}]`, modal.hidden === true);
    }

    // Scrim click closes; mode switch + More options still work.
    d.getElementById("rail-help").click(); await tick();
    d.getElementById("help-scrim").click(); await tick();
    check(`${tag}: scrim click closes modal`, modal.hidden === true);
    const viewsBtn = d.querySelector('.mode-btn[data-mode="views"]');
    viewsBtn.click(); await tick();
    check(`${tag}: Views mode switch works`,
      d.getElementById("views-options").hidden === false);
    d.getElementById("more-toggle").click(); await tick();
    check(`${tag}: More options expands`,
      d.getElementById("more-body").hidden === false);
  }
}

// --- Stage B destination flow (executed clicks, visible text) -----------
for (const side of ["gui", "web"]) {
  const tag = `${side} destination`;
  const w = await loadSide(side);
  const d = w.document;
  const preview = () => d.getElementById("package-preview").textContent;
  const select = d.getElementById("destination");
  const setDestination = async (value) => {
    select.value = value;
    select.dispatchEvent(new w.Event("change", { bubbles: true }));
    await tick();
  };
  const box = (value) =>
    d.querySelector(`.custom-format[value="${value}"]`);

  check(`${tag}: select exists, AutoCAD default`,
    !!select && select.value === "autocad" &&
    d.getElementById("destination-card").hidden === false);
  check(`${tag}: dropzone lists hub inputs`,
    d.getElementById("dropzone").textContent.includes(
      "Drop .ply, .obj, .e57, .las, .laz, or .glb files here"));
  if (side === "web") {
    check(`${tag}: file input accept lists hub inputs`,
      d.getElementById("file-input").getAttribute("accept") ===
        ".ply,.obj,.e57,.las,.laz,.glb");
  }
  check(`${tag}: AutoCAD preview with placeholder name`,
    preview() ===
      "name.dxf · name.e57 · texture · scanforge-report.txt → name_scanforge/");
  await setDestination("recap");
  check(`${tag}: ReCap preview updates`,
    preview().includes("name.e57 · name.las") && !preview().includes(".dxf"));
  await setDestination("3dsmax");
  check(`${tag}: 3ds Max preview updates`,
    preview().includes("name.glb · name.obj · name.mtl · textures"));
  await setDestination("custom");
  check(`${tag}: Custom reveals format matrix`,
    d.getElementById("custom-formats").hidden === false &&
    preview().includes("name.dxf"));
  box("glb").click(); await tick();
  check(`${tag}: preview follows custom checks`,
    preview().includes("name.dxf") && preview().includes("name.glb"));
  box("dxf").click(); box("glb").click(); await tick();
  check(`${tag}: unchecking all shows hint, preview has no formats`,
    d.getElementById("custom-formats-hint").hidden === false &&
    !preview().includes(".dxf") && !preview().includes(".glb"));

  // Add a stubbed file: metadata line, declared units, preview name.
  if (side === "gui") {
    d.getElementById("dropzone").click(); await tick(); await tick();
    const dialog = w.__invokeCalls.find(([c]) => c === "plugin:dialog|open");
    check(`${tag}: dialog filter lists hub inputs`,
      JSON.stringify(dialog[1].options.filters[0].extensions) ===
        JSON.stringify(["ply", "obj", "e57", "las", "laz", "glb"]));
  } else {
    const input = d.getElementById("file-input");
    Object.defineProperty(input, "files", {
      value: [new w.File(["scan"], "house.e57")], configurable: true,
    });
    input.dispatchEvent(new w.Event("change", { bubbles: true }));
    await tick(); await tick();
  }
  const desc = d.querySelector("#files .desc");
  check(`${tag}: metadata line renders inspect description`,
    !!desc && desc.textContent.includes("E57 · 1,234 points") &&
    desc.textContent.includes("Units: meters (from file)"));
  check(`${tag}: declared units prepopulate Units in file`,
    d.getElementById("units-source").value === "m");
  check(`${tag}: preview uses first file base name`,
    preview().endsWith("→ house_scanforge/"));
  check(`${tag}: no custom format disables Convert with hint label`,
    d.getElementById("convert").disabled === true &&
    d.getElementById("convert").textContent === "Select at least one format");
  box("e57").click(); await tick();
  check(`${tag}: checking a format enables Convert, label is Convert`,
    d.getElementById("convert").disabled === false &&
    d.getElementById("convert").textContent === "Convert" &&
    preview().includes("house.e57"));

  // LAZ shows as a bad file carrying the remedy message.
  if (side === "gui") {
    d.getElementById("dropzone").click(); await tick(); await tick();
  } else {
    const input = d.getElementById("file-input");
    Object.defineProperty(input, "files", {
      value: [new w.File(["scan"], "scan.laz")], configurable: true,
    });
    input.dispatchEvent(new w.Event("change", { bubbles: true }));
    await tick(); await tick();
  }
  const bad = d.querySelector("#files .desc.bad");
  check(`${tag}: LAZ bad file shows remedy`,
    !!bad && bad.textContent.includes("decompress it to .las"));

  // Convert with Custom E57: request contract + results + clear-upload.
  d.getElementById("convert").click();
  await tick(); await tick(); await tick();
  if (side === "gui") {
    const call = w.__invokeCalls.find(([c]) => c === "convert_files");
    check(`${tag}: convert_files sends destination null + formats csv`,
      !!call && call[1].request.destination === null &&
      call[1].request.formats === "e57");
  } else {
    const args = w.__convertHubArgs || [];
    check(`${tag}: convert_hub sends destination "" + formats csv`,
      args[7] === "" && args[8] === "e57");
    check(`${tag}: download ZIP named house_scanforge.zip`,
      w.__downloadName === "house_scanforge.zip");
  }
  check(`${tag}: results list package files`,
    d.getElementById("results").textContent.includes("house.e57") &&
    d.getElementById("results").textContent.includes("scanforge-report.txt"));
  check(`${tag}: succeeded file cleared, bad file kept`,
    !d.getElementById("files").textContent.includes("house.e57") &&
    d.getElementById("files").textContent.includes("scan.laz"));

  // Destination card hidden in Views mode, back in Convert mode.
  d.querySelector('.mode-btn[data-mode="views"]').click(); await tick();
  check(`${tag}: card hidden in Views mode`,
    d.getElementById("destination-card").hidden === true);
  d.querySelector('.mode-btn[data-mode="convert"]').click(); await tick();
  check(`${tag}: card back in Convert mode`,
    d.getElementById("destination-card").hidden === false);
}

if (failures) { console.error(`${failures} UI test failure(s)`); process.exit(1); }
console.log("All executed UI tests passed.");
