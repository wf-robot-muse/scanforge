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
  ["convert", "Convert"], ["views", "Views"], ["file", "File / type"],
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
  w.__TAURI__ = {
    core: { invoke: async (cmd) =>
      cmd === "help_topics" ? TOPICS_JSON :
      cmd === "version" ? "1.0.1" : null },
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
      `await Promise.resolve({ default: async () => {}, convert_ply: () => {},
        inspect_ply: () => {}, views_ply: () => {},
        help_topics: () => ${JSON.stringify(TOPICS_JSON)}, version: () => "1.0.1" })`);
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
    // v1.0.2 regression: malformed nesting put help-modal inside the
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

if (failures) { console.error(`${failures} UI test failure(s)`); process.exit(1); }
console.log("All executed UI tests passed.");
