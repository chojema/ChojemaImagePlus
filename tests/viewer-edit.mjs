import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { chromium, webkit } from "playwright";
import { preview } from "vite";

const { minWidth, minHeight } = JSON.parse(await readFile("src-tauri/tauri.conf.json", "utf8")).app.windows[0];
const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
const url = `http://127.0.0.1:${server.httpServer.address().port}`;
// 120×80 in four colors, so every turn, flip and crop is recognizable.
const photo = `<svg xmlns="http://www.w3.org/2000/svg" width="120" height="80"><rect width="60" height="40" fill="#f00"/>
<rect x="60" width="60" height="40" fill="#0f0"/><rect y="40" width="60" height="40" fill="#00f"/><rect x="60" y="40" width="60" height="40" fill="#ff0"/></svg>`;

const action = (page, name) => page.locator(`#bar [data-action="${name}"]`);
const calls = (page, command) => page.evaluate((c) => window.calls.filter((x) => x.command === c).map((x) => x.args), command);
const name = (page) => page.locator("#info-name").textContent();

/** Names of the colors at the four corners of the edited picture, clockwise from the top left. */
const corners = (page) => page.locator("#edited").evaluate((canvas) => {
  const ctx = canvas.getContext("2d");
  const { width: w, height: h } = canvas;
  const names = { "255,0,0": "red", "0,255,0": "green", "0,0,255": "blue", "255,255,0": "yellow" };
  return [[2, 2], [w - 3, 2], [w - 3, h - 3], [2, h - 3]]
    .map(([x, y]) => names[ctx.getImageData(x, y, 1, 1).data.slice(0, 3).join(",")] ?? "other").concat(`${w}x${h}`).join(" ");
});

async function flow(engine) {
  const browser = await engine.launch();
  try {
    const page = await browser.newPage({ locale: "en-US", viewport: { width: 1200, height: 800 } });
    page.setDefaultTimeout(5000);
    const errors = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route("**/photo?*", (route) => route.fulfill({ contentType: "image/svg+xml", body: photo }));
    await page.addInitScript(() => {
      const callbacks = {};
      let id = 0;
      const entry = (n) => ({ name: n, path: `/Photos/${n}`, size: 256, modified: 0 });
      window.calls = [];
      window.listeners = {};
      // Not awaited: the handler waits for the dialog the test answers next.
      window.fire = (event) => { void callbacks[window.listeners[event]]({ event, id: 1, payload: null }); };
      window.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
        transformCallback: (fn) => { callbacks[++id] = fn; return id; },
        convertFileSrc: () => "/photo",
        invoke: async (command, args) => {
          window.calls.push({ command, args });
          if (command === "plugin:event|listen") { window.listeners[args.event] = args.handler; return args.handler; }
          if (command === "edit_save") {
            if (window.failSave) throw "other:disk error";
            return args.mode === "copy" ? entry("A_edit.png") : { ...entry(args.src.split("/").pop()), modified: 1 };
          }
          if (command === "export_plan") return args.sources.map((src) => ({ src, name: "A.jpg", exists: false, same: false }));
          if (command === "export_run") return { done: args.jobs.map((j) => j.src), skipped: 0, failed: [], cancelled: false };
          return ({
            browse: { folders: [], images: [entry("A.png"), entry("B.png"), entry("C.png")] },
            settings_get: { startup: "last", mainFolder: "/Photos" },
            image_extensions: ["png"], video_extensions: [], take_launch_paths: [], edit_can_overwrite: true,
            library_get: { favorites: [], recent: [] }, folder_roots: { drives: [{ path: "/", name: "Disk", has_children: true }], places: [] },
            folder_children: [...Array.from({ length: 60 }, (_, i) => `Folder ${i}`), "Photos"].map((n) => ({ path: `/${n}`, name: n, has_children: false })),
          })[command];
        },
      };
    });
    await page.goto(url);
    const open = async () => {
      await page.locator(".cell[data-index]").first().dblclick();
      await page.locator("#image.visible").waitFor();
    };
    await open();

    const bar = await (async () => {
      await page.setViewportSize({ width: minWidth, height: minHeight });
      const out = await page.locator("#bar .tools button").evaluateAll((buttons) => buttons.filter((b) => {
        const r = b.getBoundingClientRect();
        return !r.width || r.left < 0 || r.right > innerWidth + 1 || r.bottom > innerHeight + 1;
      }).map((b) => b.dataset.action));
      await page.setViewportSize({ width: 1200, height: 800 });
      return out;
    })();
    assert.deepEqual(bar, [], "every button fits the smallest window");
    assert.equal(await action(page, "save").isDisabled(), true);
    assert.equal(await action(page, "export").isEnabled(), true);

    // Rotation alone can be saved but does not hold the viewer back.
    await page.keyboard.press("r");
    assert.equal(await action(page, "save").isEnabled(), true);
    await page.keyboard.press("ArrowRight");
    assert.equal(await name(page), "B.png");
    assert.equal(await page.locator(".modal").count(), 0);
    assert.equal(await action(page, "save").isDisabled(), true, "the rotation was dropped with the photo");
    await page.keyboard.press("ArrowLeft");
    await page.locator("#image.visible").waitFor();
    for (let i = 0; i < 4; i++) await page.keyboard.press("r");
    assert.equal(await action(page, "save").isDisabled(), true, "a full turn is no change");

    // Viewer rotation carries into the editor; flip, crop and border come back as one picture.
    await page.keyboard.press("r");
    await page.keyboard.press("e");
    await page.locator("#editor:not([hidden])").waitFor();
    await page.locator("[data-ed=flip-h]").click();
    await page.locator("#ed-apply").click();
    await page.locator("#edited.visible").waitFor();
    assert.equal(await corners(page), "red blue yellow green 80x120");
    assert.equal((await calls(page, "edit_save")).length, 0, "applying writes nothing");

    // A turn in the viewer is composed with the edit exactly as a fresh rendering shows it.
    await page.keyboard.press("r");
    await page.keyboard.press("e");
    await page.locator("#ed-apply").click();
    assert.equal(await corners(page), "green red blue yellow 120x80");

    // Crop to the left half by dragging the right edge, then turn and re-render.
    await page.keyboard.press("e");
    const stage = await page.locator("#ed-canvas").boundingBox();
    const cx = stage.x + stage.width / 2;
    const cy = stage.y + stage.height / 2;
    const scale = Math.min((stage.width - 56) / 120, (stage.height - 56) / 80, 4);
    await page.mouse.move(cx + 60 * scale, cy);
    await page.mouse.down();
    await page.mouse.move(cx, cy, { steps: 4 });
    await page.mouse.up();
    await page.locator("#ed-apply").click();
    assert.equal(await corners(page), "green green yellow yellow 60x80");
    await page.keyboard.press("l");
    await page.keyboard.press("e");
    await page.locator("#ed-apply").click();
    assert.equal(await corners(page), "green yellow yellow green 80x60");

    // Leaving asks; cancelling stays with the changes.
    for (const leave of [() => page.keyboard.press("ArrowRight"), () => page.keyboard.press("Escape"), () => page.evaluate(() => window.fire("tauri://close-requested"))]) {
      await leave();
      await page.locator(".modal").waitFor();
      await page.locator(".modal button", { hasText: "Cancel" }).click();
      assert.equal(await name(page), "A.png");
      assert.equal(await page.locator("#edited.visible").count(), 1);
    }
    assert.equal((await calls(page, "plugin:window|destroy")).length, 0);

    // Saving in another format passes the changes on and settles the question.
    await action(page, "export").click();
    await page.locator("#ex-start").click();
    await page.waitForFunction(() => window.calls.some((c) => c.command === "export_run"));
    const [{ options }] = await calls(page, "export_run");
    assert.ok(options.edit.flip_h && options.edit.crop);
    await page.waitForFunction(() => document.activeElement === document.body); // The closed dialog gives up the focus.
    await page.keyboard.press("ArrowRight");
    await page.waitForFunction(() => document.querySelector("#info-name").textContent === "B.png");

    // A failed save keeps the photo and its changes.
    const flip = async () => {
      await page.locator("#image.visible").waitFor();
      await page.keyboard.press("e");
      await page.locator("[data-ed=flip-v]").click();
      await page.locator("#ed-apply").click();
      await page.locator("#edited.visible").waitFor();
    };
    await flip();
    await page.evaluate(() => (window.failSave = true));
    await page.keyboard.press("ArrowRight");
    await page.locator(".modal button", { hasText: "Save a copy" }).click();
    await page.waitForFunction(() => document.querySelector("#toast")?.textContent.includes("disk error") ?? document.body.textContent.includes("disk error"));
    assert.equal(await name(page), "B.png");
    assert.equal(await action(page, "save").isEnabled(), true);
    await page.evaluate(() => (window.failSave = false));

    // Replacing reloads the photo so the same changes cannot be applied twice.
    await page.keyboard.press("Control+s");
    await page.locator(".modal button", { hasText: "Replace original" }).click();
    await page.locator("#image.visible").waitFor();
    const saved = (await calls(page, "edit_save")).at(-1);
    assert.equal(saved.mode, "overwrite");
    assert.equal(saved.edit.flip_v, true);
    assert.equal(await action(page, "save").isDisabled(), true);

    // Discarding moves on, and reverting shows the original.
    await flip();
    await page.keyboard.press("ArrowRight");
    await page.locator(".modal button", { hasText: "Don’t save" }).click();
    await page.waitForFunction(() => document.querySelector("#info-name").textContent === "C.png");
    await flip();
    await action(page, "revert").click();
    await page.locator("#image.visible").waitFor();
    assert.equal(await page.locator("#edited.visible").count(), 0);

    // Back in the gallery the folder is in sight, even if its branch was closed or scrolled away.
    const folderInSight = () => page.waitForFunction(() => {
      const row = document.querySelector("#tree .node.active > .row");
      const area = document.querySelector(".side-scroll").getBoundingClientRect();
      const r = row?.getBoundingClientRect();
      return r && r.height > 0 && row.title === "/Photos" && r.top >= area.top && r.bottom <= area.bottom + 1;
    });
    const title = (expected) => page.waitForFunction((want) =>
      window.calls.filter((c) => c.command === "plugin:window|set_title").at(-1)?.args.value === want, expected);
    await title("C.png - /Photos");
    await page.keyboard.press("Escape");
    await folderInSight();
    // The title follows the selection, not the photo viewed last.
    await title("C.png - /Photos");
    await page.locator('.cell[data-index="1"]').click();
    await title("B.png - /Photos");
    await page.keyboard.press("ControlOrMeta+a");
    await title("Photos - /Photos");
    for (const hide of [
      () => page.locator("#tree .twisty").first().click(),
      () => page.locator(".side-scroll").evaluate((el) => (el.scrollTop = 0)),
    ]) {
      await page.locator(".side-scroll").evaluate((el) => (el.scrollTop = 0));
      await hide();
      await open();
      await page.keyboard.press("Escape");
      await folderInSight();
    }

    // With nothing unsaved the window closes.
    await page.evaluate(() => window.fire("tauri://close-requested"));
    await page.waitForFunction(() => window.calls.some((c) => c.command === "plugin:window|destroy"));
    assert.deepEqual(errors, []);
  } finally {
    await browser.close();
  }
}

try {
  for (const [label, engine] of Object.entries({ chromium, webkit })) {
    await flow(engine);
    console.log(`${label}: viewer edit and save passed`);
  }
} finally {
  server.httpServer.closeAllConnections();
  await new Promise((resolve) => server.httpServer.close(resolve));
}
