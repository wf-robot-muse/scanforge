// PlyForge UI contract checks (v0.4.0): lightweight static assertions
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
    "beginOutputRun()",
    "finishOutputRun(",
    "appendOutputLog(",
    'els.outputClear.addEventListener("click", clearOutput)',
    'els.outputScrim.addEventListener("click", closeOutput)',
    "setOutputState(\"running\"",
  ]) {
    check(`${side}: app.js wires ${needle}`, js.includes(needle));
  }
  check(`${side}: clear during run keeps progress (guarded by converting)`,
    js.includes("if (!converting) {"));
  check(`${side}: overlay styled responsively`,
    css.includes(".output-overlay") && css.includes("calc(100vw - 2rem)"));

  // Declared units: surfaced + prepopulated, output left as "Same".
  check(`${side}: app.js reads declared_units`, js.includes("info.declared_units"));
  check(`${side}: app.js prepopulates Units in file`,
    js.includes("els.unitsSource.value = code"));
  check(`${side}: app.js shows units from file in metadata`,
    js.includes("(from file)"));
}

// Rust inspect surfaces.
const tauri = read("src-tauri/src/lib.rs");
check("tauri: inspect returns declared_units",
  tauri.includes("declared_units: Option<String>") &&
    tauri.includes("info.declared_units"));
const wasm = read("crates/plyforge-wasm/src/lib.rs");
check("wasm: inspect returns declared_units",
  wasm.includes('\\"declared_units\\":') && wasm.includes("info.declared_units"));

if (failures > 0) {
  console.error(`\n${failures} UI contract check(s) failed.`);
  process.exit(1);
}
console.log("\nAll UI contract checks passed.");
