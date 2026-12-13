import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { chromium, webkit } from "playwright";
import { preview } from "vite";

const { minWidth, minHeight } = JSON.parse(await readFile("src-tauri/tauri.conf.json", "utf8")).app.windows[0];
const server = await preview({ preview: { host: "127.0.0.1", port: 0 } });
const url = `http://127.0.0.1:${server.httpServer.address().port}`;

async function start(browser, options) {
  const page = await browser.newPage({ locale: "ko-KR", viewport: { width: 900, height: 640 } });
  page.setDefaultTimeout(5000);
  await page.addInitScript((options) => {
    const callbacks = {};
    const listeners = {};
    let id = 0;
    window.calls = [];
    window.updater = options;
    window.progress = (n) => { void callbacks[listeners["update-progress"]]({ event: "update-progress", id: 1, payload: n }); };
    window.__TAURI_INTERNALS__ = {
      metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
      transformCallback: (fn) => { callbacks[++id] = fn; return id; },
      convertFileSrc: () => "",
      invoke: async (command, args) => {
        window.calls.push(command);
        if (command === "plugin:event|listen") { listeners[args.event] = args.handler; return args.handler; }
        if (command === "update_check") {
          if (window.updater.offline) throw "offline";
          return window.updater.version ? { version: window.updater.version, notes: "- English", notes_ko: "- 한국어\n".repeat(40) } : null;
        }
        if (command === "update_install") return new Promise((_, reject) => (window.failInstall = () => reject("bad signature")));
        return ({
          settings_get: { startup: "empty", updateCheck: !!options.auto }, "plugin:app|version": "0.22.0",
          image_extensions: [], video_extensions: [], take_launch_paths: [],
          library_get: { favorites: [], recent: [] }, folder_roots: { drives: [], places: [] },
        })[command];
      },
    };
  }, options);
  await page.goto(url);
  await page.locator(".gallery").waitFor();
  return page;
}
const checks = (page) => page.evaluate(() => window.calls.filter((c) => c === "update_check").length);

try {
  for (const [name, engine] of Object.entries({ chromium, webkit })) {
    const browser = await engine.launch();
    try {
      // Nothing is contacted until asked; being offline or current is reported plainly.
      let page = await start(browser, { offline: true });
      await page.waitForTimeout(300);
      assert.equal(await checks(page), 0);
      await page.locator("#about-button").click();
      const button = page.locator("#update-button");
      const status = page.locator("#update-status");
      await button.click();
      await page.locator("#update-page").waitFor();
      assert.match(await status.textContent(), /확인하지 못했습니다/);
      await page.evaluate(() => (window.updater = {}));
      await button.click();
      await page.waitForFunction(() => document.querySelector("#update-status").textContent.includes("최신 버전"));

      // An update shows its notes, installs on request and cannot be closed halfway.
      await page.evaluate(() => (window.updater = { version: "0.23.0" }));
      await button.click();
      await page.locator("#update-notes").waitFor();
      assert.match(await page.locator("#update-notes").textContent(), /한국어/);
      await page.setViewportSize({ width: minWidth, height: minHeight });
      for (const id of ["#update-button", "#about-close"]) {
        await page.locator(id).scrollIntoViewIfNeeded();
        const box = await page.locator(id).boundingBox();
        assert.ok(box.y >= 0 && box.y + box.height <= minHeight, `${id} is reachable in the smallest window`);
      }
      assert.equal(await page.evaluate(() => window.calls.includes("update_install")), false);
      await button.click();
      await page.waitForFunction(() => window.failInstall);
      await page.evaluate(() => window.progress(42));
      assert.match(await status.textContent(), /42%/);
      await page.keyboard.press("Escape");
      assert.equal(await page.locator("#about").isVisible(), true);
      await page.evaluate(() => window.failInstall());
      await page.locator("#update-page").waitFor();
      await page.locator("#about-close").click();
      assert.equal(await page.locator("#about").isVisible(), false);
      await page.close();

      // The optional check at launch only marks the About button.
      page = await start(browser, { auto: true, version: "0.23.0" });
      await page.locator("#about-button.has-update").waitFor();
      assert.match(await page.locator("#toast").textContent(), /0\.23\.0/);
      assert.equal(await page.evaluate(() => window.calls.includes("update_install")), false);
      await page.close();
      console.log(`${name}: update check and install passed`);
    } finally {
      await browser.close();
    }
  }
} finally {
  server.httpServer.closeAllConnections();
  await new Promise((resolve) => server.httpServer.close(resolve));
}
