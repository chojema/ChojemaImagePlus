import assert from "node:assert/strict";
import { chromium, webkit } from "playwright";
import { preview } from "vite";

const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
const url = `http://127.0.0.1:${server.httpServer.address().port}`;
const photo = `<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><rect width="120" height="80" fill="#468"/></svg>`;

async function flow(engine) {
  const browser = await engine.launch();
  try {
    const page = await browser.newPage({ locale: "en-US", viewport: { width: 1200, height: 800 } });
    page.setDefaultTimeout(5000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route("**/photo?*", (route) => route.fulfill({ contentType: "image/svg+xml", body: photo }));
    await page.addInitScript(() => {
      let id = 0;
      const entry = (n) => ({ name: n, path: `/Photos/${n}`, size: 256, modified: 0 });
      window.sent = [];
      window.undone = 0;
      window.labels = { title: "Old", tags: ["one", "a, b"] };
      window.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
        transformCallback: () => ++id,
        convertFileSrc: () => "/photo",
        invoke: async (command, args) => {
          const outcome = (paths) => ({ done: paths.map((p) => ({ from: p, to: p })), skipped: 0, failed: [], overwritten: 0, cancelled: false });
          if (command === "photo_info") return structuredClone(window.labels);
          if (command === "labels_undo") { window.undone++; window.labels = { title: "Old", tags: ["one"] }; return outcome(["/Photos/A.jpg"]); }
          if (command === "labels_set") {
            window.sent.push(args);
            const { title, add, remove } = args.change;
            const tags = window.labels.tags.filter((t) => !remove.includes(t));
            window.labels = { title: title ?? window.labels.title, tags: [...tags, ...add] };
            return outcome(args.paths);
          }
          return ({
            browse: { folders: [], images: ["A.jpg", "B.JPEG", "C.png"].map(entry) },
            settings_get: { startup: "last", mainFolder: "/Photos" },
            image_extensions: ["jpg", "jpeg", "png"], video_extensions: [], take_launch_paths: [], edit_can_overwrite: true,
            library_get: { favorites: [], recent: [] }, folder_roots: { drives: [], places: [] }, folder_children: [],
          })[command];
        },
      };
    });
    await page.goto(url);
    const cell = (i) => page.locator(".cell[data-index]").nth(i);
    const field = (i) => page.locator(".dialog-input input").nth(i);
    const save = () => page.locator(".modal .primary").click();
    const sent = () => page.evaluate(() => window.sent.splice(0));
    const details = page.locator("#photo-details-content");

    await cell(0).dblclick();
    const edit = details.getByRole("button", { name: "Edit", exact: true });
    await edit.click();
    assert.deepEqual([await field(0).inputValue(), await field(1).inputValue()], ["Old", 'one, "a, b"']);
    await save();
    assert.deepEqual(await sent(), [], "nothing edited, nothing written");
    await edit.click();
    await field(1).fill('"a, b", two , two2,,');
    await field(1).press("Enter");
    assert.deepEqual(await sent(), [{ paths: ["/Photos/A.jpg"], change: { title: null, add: ["two", "two2"], remove: ["one"] } }]);
    await details.getByText("a, b, two, two2").waitFor();
    await page.keyboard.press("ControlOrMeta+z");
    await details.getByText("one", { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => window.undone), 1);
    await edit.click();
    await field(0).fill("");
    await page.setViewportSize({ width: 480, height: 320 });
    assert(await page.locator(".modal .primary").isVisible());
    await page.setViewportSize({ width: 1200, height: 800 });
    await save();
    assert.deepEqual((await sent())[0].change, { title: "", add: [], remove: [] }, "one photo's title can be removed");

    for (const _ of [0, 1]) await page.keyboard.press("ArrowRight");
    await page.locator("#info-name", { hasText: "C.png" }).waitFor();
    await details.getByText("Shooting information", { exact: true }).waitFor();
    assert.equal(await edit.count(), 0, "only JPEGs can be edited");
    await page.keyboard.press("Escape");

    const menu = page.getByRole("menuitem", { name: "Edit title and tags…" });
    await cell(2).click();
    await cell(2).click({ button: "right" });
    assert.equal(await menu.isDisabled(), true);
    await page.keyboard.press("Escape");
    await cell(0).click();
    await cell(2).click({ modifiers: ["Shift"] });
    await cell(1).click({ button: "right" });
    await menu.click();
    assert.match(await page.locator(".modal .dialog").textContent(), /2 photos.*1 non-JPEG file left out/);
    await field(1).fill("trip");
    await field(2).fill("one");
    await save();
    assert.deepEqual(await sent(), [{ paths: ["/Photos/A.jpg", "/Photos/B.JPEG"], change: { title: null, add: ["trip"], remove: ["one"] } }]);
    assert.match(await page.locator("#toast").textContent(), /Saved title and tags of 2 photos/);
    await page.keyboard.press("ControlOrMeta+z");
    await page.waitForFunction(() => window.undone === 2);
    assert.deepEqual(errors, []);
    console.log(`${engine.name()}: title and tag editing passed`);
  } finally {
    await browser.close();
  }
}

try {
  await Promise.all([chromium, webkit].map(flow));
} finally {
  server.httpServer.closeAllConnections();
  await new Promise((resolve) => server.httpServer.close(resolve));
}
