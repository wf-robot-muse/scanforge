// Real-browser executed UI tests (v1.0.2, Wade's full-unit-testing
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
        window.__TAURI__ = {
          core: { invoke: async (cmd) =>
            cmd === "help_topics" ? topicsJson :
            cmd === "history_load" ? "[]" :
            cmd === "version" ? "test" : null },
          event: { listen: async () => () => {} },
        };
      }, TOPICS_JSON);
    } else {
      await page.route("**/pkg/scanforge_wasm.js", (route) => route.fulfill({
        contentType: "text/javascript",
        body: `export default async () => {};
          export const convert_ply = () => {}; export const inspect_ply = () => {};
          export const views_ply = () => {}; export const version = () => "test";
          export const help_topics = () => ${JSON.stringify(TOPICS_JSON)};`,
      }));
    }
    await page.goto(`${base}/${side}/index.html`, { waitUntil: "networkidle" });
    await page.waitForTimeout(400);
    check(`${tag}: no page errors on load`, errors.length === 0);
    if (errors.length) console.error(errors.join("\n"));

    // Structural regression (v1.0.2): help modal must not be nested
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

    // Views mode info buttons.
    const viewsBtn = page.locator('.mode-btn[data-mode="views"]:visible').first();
    await viewsBtn.click();
    await page.waitForTimeout(200);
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
