// Real-browser executed UI tests (v1.1.0, Wade's full-unit-testing
// directive): drive the actual gui/ and web/ frontends in headless
// Chromium, click Help / ? and every visible section info button, and
// assert the help panel is VISIBLY rendered (non-zero bounding box,
// correct title) — not merely unhidden in the DOM.
//
// Why this exists: v1.0.1's jsdom tests passed while help was dead in
// a real browser. Root cause was malformed HTML nesting (help-modal
// inside the hidden output-overlay, from a duplicated output-foot
// div): handlers fired, `hidden` flipped, but the panel rendered at
// 0x0. jsdom has no layout engine and cannot see that class of bug.
//
// Run: npm run test:browser
// Needs playwright-core (devDependency) and a Chromium binary:
// CI installs one (`npx playwright-core install chromium`); locally
// set CHROME_PATH to any Chrome/Chromium/headless-shell binary.
// If no browser is available the test SKIPS with a loud warning
// (exit 0) so `npm run check:js` stays runnable everywhere; CI sets
// REQUIRE_BROWSER=1 so a missing browser fails the build there.
import { createServer } from "node:http";
import { readFile } from "node:fs/promises";
import { dirname, extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
let failures = 0;
function check(label, cond) {
  if (cond) console.log(`ok - ${label}`);
  else { failures += 1; console.error(`FAIL - ${label}`); }
}

let chromium;
try {
  ({ chromium } = await import("playwright-core"));
} catch {
  console.warn("SKIP browser tests: playwright-core not installed");
  process.exit(process.env.REQUIRE_BROWSER ? 1 : 0);
}
let browser;
try {
  browser = await chromium.launch({
    executablePath: process.env.CHROME_PATH || undefined,
    args: ["--no-sandbox"],
  });
} catch (error) {
  console.warn(`SKIP browser tests: no Chromium available (${error.message.split("\n")[0]})`);
  process.exit(process.env.REQUIRE_BROWSER ? 1 : 0);
}

// Static server for the repo root; the web WASM package is stubbed at
// the network layer (help content only) so this test needs no Rust
// build — layout and click behavior are what is under test.
const MIME = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".png": "image/png", ".svg": "image/svg+xml" };
const server = createServer(async (req, res) => {
  try {
    const path = normalize(join(root, decodeURIComponent(new URL(req.url, "http://x").pathname)));
    if (!path.startsWith(root)) throw new Error("outside root");
    const body = await readFile(path);
    res.writeHead(200, { "content-type": MIME[extname(path)] || "application/octet-stream" });
    res.end(body);
  } catch { res.writeHead(404); res.end("not found"); }
});
await new Promise((r) => server.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${server.address().port}`;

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

async function panelState(page) {
  return page.evaluate(() => {
    const m = document.getElementById("help-modal");
    const r = document.getElementById("help-panel").getBoundingClientRect();
    return {
      hidden: m.hidden, width: r.width, height: r.height,
      title: document.getElementById("help-title").textContent,
      body: document.getElementById("help-body").textContent,
    };
  });
}
const visiblyOpen = (s) => !s.hidden && s.width > 200 && s.height > 100;

for (const side of ["web", "gui"]) {
  for (const width of [420, 1100]) {
    const tag = `${side} @${width}px`;
    const page = await browser.newPage({ viewport: { width, height: 900 } });
    const errors = [];
    page.on("pageerror", (e) => errors.push(String(e)));
    if (side === "gui") {
      await page.addInitScript((topicsJson) => {
        window.__invokeCalls = [];
        window.__TAURI__ = {
          core: { invoke: async (cmd, args) => {
            window.__invokeCalls.push([cmd, args]);
            if (cmd === "help_topics") return topicsJson;
            if (cmd === "history_load") return "[]";
            if (cmd === "version") return "test";
            if (cmd === "plugin:dialog|open") return ["/tmp/house.e57"];
            if (cmd === "inspect") return {
              name: "house.e57",
              description: "E57 · 1,234 points · 2.0 × 3.0 × 1.0",
              declared_units: "m", declared_units_name: "meters",
            };
            if (cmd === "convert_files") return {
              converted: 1, failed: 0,
              results: [{
                input: args.request.paths[0],
                output: "/tmp/house_scanforge", ok: true,
                message: "E57: 1,234 vertices in.", notes: [],
                folder: "/tmp/house_scanforge",
                files: ["house.e57", "scanforge-report.txt"],
                destination: null, destination_label: null,
                formats: ["e57"], format_labels: ["E57"],
              }],
            };
            return null;
          } },
          event: { listen: async () => () => {} },
        };
      }, TOPICS_JSON);
    } else {
      await page.route("**/pkg/scanforge_wasm.js", (route) => route.fulfill({
        contentType: "text/javascript",
        body: `export default async () => {};
          export const convert_hub = (...args) => {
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
          };
          export const inspect_any = (bytes, label) => JSON.stringify({
            name: label,
            description: "E57 · 1,234 points · 2.0 × 3.0 × 1.0",
            declared_units: "m", declared_units_name: "meters",
          });
          export const views_ply = () => {}; export const version = () => "test";
          export const help_topics = () => ${JSON.stringify(TOPICS_JSON)};`,
      }));
    }
    await page.goto(`${base}/${side}/index.html`, { waitUntil: "networkidle" });
    await page.waitForTimeout(400);
    check(`${tag}: no page errors on load`, errors.length === 0);
    if (errors.length) console.error(errors.join("\n"));

    // Structural regression (v1.1.0): help modal must not be nested
    // inside the hidden output overlay.
    check(`${tag}: help modal is a direct child of body`,
      await page.evaluate(() =>
        document.getElementById("help-modal").parentElement === document.body));

    // Primary help: whichever of rail Help / top-bar ? is visible.
    for (const sel of ["#rail-help", "#help-btn"]) {
      if (!(await page.locator(sel).isVisible())) continue;
      await page.locator(sel).click();
      await page.waitForTimeout(300);
      const s = await panelState(page);
      check(`${tag}: ${sel} opens visibly-rendered help`, visiblyOpen(s));
      check(`${tag}: ${sel} shows all topics`,
        TOPICS.every((t) => s.body.includes(t.title)));
      await page.keyboard.press("Escape");
      await page.waitForTimeout(200);
      check(`${tag}: Esc closes help`, (await panelState(page)).hidden === true);
    }

    // Every section info button that can be made visible: expand
    // More options, switch to Views for the views-* topics, and open
    // the output overlay for the progress topic.
    await page.locator("#more-toggle").click();
    await page.waitForTimeout(200);
    const infos = page.locator("[data-help]");
    const count = await infos.count();
    let clicked = 0;
    for (let i = 0; i < count; i += 1) {
      const btn = infos.nth(i);
      const id = await btn.getAttribute("data-help");
      if (!(await btn.isVisible())) continue;
      await btn.scrollIntoViewIfNeeded();
      await btn.click();
      await page.waitForTimeout(250);
      const s = await panelState(page);
      check(`${tag}: info[${id}] opens visibly with title "${titleOf[id]}"`,
        visiblyOpen(s) && s.title === titleOf[id] && s.body.includes(`Body of ${id}.`));
      clicked += 1;
      await page.locator("#help-close").click();
      await page.waitForTimeout(150);
      check(`${tag}: Close closes info[${id}]`, (await panelState(page)).hidden === true);
    }
    check(`${tag}: clicked at least 4 info buttons (got ${clicked})`, clicked >= 4);

    // Stage B destination card: real selects/clicks, preview must be
    // VISIBLY rendered (bounding box) with the right package text.
    const previewState = async () => {
      const loc = page.locator("#package-preview");
      const box = await loc.boundingBox();
      return { text: await loc.textContent(), box };
    };
    const previewVisible = (st, needle) =>
      !!st.box && st.box.width > 50 && st.box.height > 0 &&
      st.text.includes(needle);
    check(`${tag}: destination defaults to AutoCAD`,
      (await page.locator("#destination").inputValue()) === "autocad");
    check(`${tag}: AutoCAD package preview visible`,
      previewVisible(await previewState(),
        "name.dxf · name.e57 · texture · scanforge-report.txt → name_scanforge/"));
    await page.selectOption("#destination", "recap");
    await page.waitForTimeout(200);
    check(`${tag}: ReCap preview visible after select`,
      previewVisible(await previewState(), "name.e57 · name.las"));
    await page.selectOption("#destination", "3dsmax");
    await page.waitForTimeout(200);
    check(`${tag}: 3ds Max preview visible after select`,
      previewVisible(await previewState(),
        "name.glb · name.obj · name.mtl · textures"));
    await page.selectOption("#destination", "custom");
    await page.waitForTimeout(200);
    const matrixBox = await page.locator("#custom-formats").boundingBox();
    check(`${tag}: Custom format matrix visibly rendered`,
      !!matrixBox && matrixBox.width > 50 && matrixBox.height > 0 &&
      previewVisible(await previewState(), "name.dxf"));
    await page.locator('.custom-format[value="glb"]').check();
    await page.waitForTimeout(200);
    check(`${tag}: preview follows custom checks`,
      previewVisible(await previewState(), "name.glb"));
    await page.locator('.custom-format[value="dxf"]').uncheck();
    await page.locator('.custom-format[value="glb"]').uncheck();
    await page.waitForTimeout(200);
    check(`${tag}: unchecking all shows hint visibly`,
      await page.locator("#custom-formats-hint").isVisible());

    // Stubbed file add: metadata line visibly rendered, preview
    // renamed, Convert gated on a custom format.
    if (side === "gui") {
      await page.locator("#dropzone").click();
    } else {
      await page.locator("#file-input").setInputFiles({
        name: "house.e57", mimeType: "application/octet-stream",
        buffer: Buffer.from("scan"),
      });
    }
    await page.waitForTimeout(500);
    const descLoc = page.locator("#files .desc").first();
    const descBox = await descLoc.boundingBox();
    check(`${tag}: metadata line visible after file add`,
      !!descBox && descBox.width > 50 && descBox.height > 0 &&
      (await descLoc.textContent()).includes("E57 · 1,234 points"));
    check(`${tag}: preview uses house base name`,
      previewVisible(await previewState(), "→ house_scanforge/"));
    check(`${tag}: no custom format disables Convert`,
      await page.locator("#convert").isDisabled());
    await page.locator('.custom-format[value="e57"]').check();
    await page.waitForTimeout(200);
    check(`${tag}: checking E57 enables Convert labeled Convert`,
      (await page.locator("#convert").isEnabled()) &&
      (await page.locator("#convert").textContent()).trim() === "Convert" &&
      previewVisible(await previewState(), "house.e57"));

    // Convert for real (stubbed engine): results + request contract.
    const downloadPromise = side === "web"
      ? page.waitForEvent("download", { timeout: 5000 }).catch(() => null)
      : null;
    await page.locator("#convert").scrollIntoViewIfNeeded();
    await page.locator("#convert").click();
    await page.waitForTimeout(600);
    if (downloadPromise) {
      const download = await downloadPromise;
      check(`${tag}: download ZIP named house_scanforge.zip`,
        !!download && download.suggestedFilename() === "house_scanforge.zip");
      const args = await page.evaluate(() => window.__convertHubArgs);
      check(`${tag}: convert_hub got destination "" + formats e57`,
        !!args && args[7] === "" && args[8] === "e57");
    } else {
      const request = await page.evaluate(() =>
        (window.__invokeCalls.find(([c]) => c === "convert_files") || [])[1]);
      check(`${tag}: convert_files got destination null + formats e57`,
        !!request && request.request.destination === null &&
        request.request.formats === "e57");
    }
    const filesLoc = page.locator("#results .files").first();
    const filesBox = await filesLoc.boundingBox();
    check(`${tag}: result package files visible`,
      !!filesBox && filesBox.height > 0 &&
      (await filesLoc.textContent()).includes("house.e57") &&
      (await filesLoc.textContent()).includes("scanforge-report.txt"));
    await page.locator("#output-close").click();
    await page.waitForTimeout(200);

    // Views mode info buttons.
    const viewsBtn = page.locator('.mode-btn[data-mode="views"]:visible').first();
    await viewsBtn.click();
    await page.waitForTimeout(200);
    check(`${tag}: destination card hidden in Views mode`,
      !(await page.locator("#destination-card").isVisible()));
    let viewsClicked = 0;
    for (let i = 0; i < count; i += 1) {
      const btn = infos.nth(i);
      const id = await btn.getAttribute("data-help");
      if (!id.startsWith("views-") || !(await btn.isVisible())) continue;
      await btn.scrollIntoViewIfNeeded();
      await btn.click();
      await page.waitForTimeout(250);
      const s = await panelState(page);
      check(`${tag}: views info[${id}] opens visibly`, visiblyOpen(s) && s.title === titleOf[id]);
      viewsClicked += 1;
      await page.keyboard.press("Escape");
      await page.waitForTimeout(150);
    }
    check(`${tag}: clicked views info buttons (got ${viewsClicked})`, viewsClicked >= 3);
    await page.close();
  }
}

await browser.close();
server.close();
if (failures) { console.error(`${failures} browser test failure(s)`); process.exit(1); }
console.log("All real-browser UI tests passed.");
