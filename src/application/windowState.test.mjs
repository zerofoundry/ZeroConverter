import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";
import ts from "typescript";
import * as thumbnailCache from "./thumbnailCache.mjs";
import * as outputOptions from "./outputOptions.mjs";

// Exercise the window code without starting a webview or calling desktop APIs.
function loadWindowModule(file, imports, globals = {}) {
  const source = readFileSync(new URL(file, import.meta.url), "utf8");
  const { outputText } = ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.CommonJS, target: ts.ScriptTarget.ES2020 },
  });
  const exports = {};
  runInNewContext(outputText, { exports, require: name => imports[name], ...globals });
  return exports;
}

test("switching photos hides the previous preview immediately, even when the next read fails", async () => {
  let state, effect, start;
  const { useThumbnail, requestThumbnail } = loadWindowModule("./thumbnailService.ts", {
    react: {
      useState(initial) {
        state ??= typeof initial === "function" ? initial() : initial;
        return [state, value => { state = value; }];
      },
      useEffect(fn) { effect = fn; },
    },
    "./thumbnailCache.mjs": thumbnailCache,
    "../platform/tauri/thumbnailGateway": { thumbnailGateway: {
      async getOrCreateThumbnailAsset(path) {
        if (path === "b.png") throw Error("too large");
        return { asset_url: "asset://a" };
      },
    } },
  }, { setTimeout(fn) { start = fn; } });
  await requestThumbnail("a.png");
  assert.equal(useThumbnail("a.png"), "asset://a");
  effect();
  const pending = useThumbnail("b.png");
  effect();
  start();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(pending, undefined);
  assert.equal(useThumbnail("b.png"), null);
});

test("batch cards count only this run and never call cancellations a success", () => {
  const cards = [];
  let run;
  const { useBatchCompletionNotice } = loadWindowModule("./notifications.ts", {
    react: {
      useEffect: fn => fn(),
      useRef: initial => run ??= { current: initial },
    },
    "../i18n": { default: { t: (key, args) => key + (args?.count ?? "") } },
    "../platform/tauri/receiptGateway": { receiptGateway: {
      async show(card) { cards.push(card); },
    } },
  }, { document: { hasFocus: () => false } });
  const update = (status, completed, failed, cancelled) =>
    useBatchCompletionNotice({ status, completed, failed, cancelled, queued: 0 });
  update("Active", 0, 0, 0);
  update("Completed", 0, 0, 1);
  assert.equal(cards.length, 0);
  update("Active", 0, 0, 1);
  update("Completed", 0, 1, 1);
  update("Active", 0, 1, 1);
  update("Completed", 1, 1, 1);
  assert.equal(cards[0].tone, "failure");
  assert.equal(cards[1].tone, "success");
  assert.equal(cards[1].title, "notice.allDone1");
  update("Active", 1, 1, 1);
  update("Draining", 2, 1, 1);
  update("Completed", 2, 1, 2);
  assert.equal(cards[2].tone, "warning");
  assert.match(cards[2].body, /status.cancelled/);
});

test("a failed settings read retries and never replaces saved preferences with defaults", async () => {
  let reads = 0;
  let saved = { outputDirectory: "D:/Out", optionValues: { "image:jpg": { quality: 72 } } };
  const writes = [];
  const { SettingsManager } = loadWindowModule("./settingsStore.ts", {
    "./outputOptions.mjs": outputOptions,
    "../platform/tauri/settingsGateway": {
      async getSetting() {
        if (++reads === 1 || saved === "locked") throw Error("locked");
        return saved;
      },
      async setSetting(_, value) { writes.push(value); },
    },
  });
  const loaded = await SettingsManager.load();
  assert.equal(loaded.outputDirectory, saved.outputDirectory);
  assert.equal(loaded.optionValues["image:jpg"].quality, 72);
  saved = "locked";
  await assert.rejects(SettingsManager.save({ overwrite: true }), /locked/);
  saved = { outputDirectory: 300 };
  await assert.rejects(SettingsManager.save({ overwrite: true }));
  assert.equal(writes.length, 0);
  saved = undefined;
  await SettingsManager.save({ overwrite: true });
  assert.equal(writes[0].overwrite, true);
});

test("What's New waits for the visible main window, yields to work and remembers a single display", async () => {
  let state, effect, tick, visible = false;
  const storage = new Map();
  const events = { addEventListener() {}, removeEventListener() {} };
  const { useWhatsNew } = loadWindowModule("./useWhatsNew.ts", {
    react: {
      useState(initial) {
        state ??= initial;
        return [state, value => { state = value; }];
      },
      useEffect(fn) { effect = fn; },
    },
    "../platform/tauri/windowGateway": { windowChrome: { isVisible: async () => visible } },
    "../platform/tauri/osGateway": {},
  }, {
    document: { ...events, hasFocus: () => true, querySelector: () => null },
    window: { ...events, setTimeout(fn) { tick = fn; } },
    clearTimeout() {},
    localStorage: { getItem: key => storage.get(key), setItem: (key, value) => storage.set(key, value) },
  });
  const render = (busy = false, version = "0.3.0") => {
    const close = useWhatsNew(version, { ready: true, busy });
    effect();
    return close;
  };
  render(false, "0.3.1");
  assert.equal(tick, undefined);
  render();
  await tick();
  assert.equal(storage.size, 0);
  visible = true;
  render(true);
  assert.equal(render(), null);
  assert.equal(storage.size, 0);
  state = undefined;
  render();
  await tick();
  assert.equal(typeof render(), "function");
  assert.equal(render(true), null);
  state = undefined;
  render();
  await tick();
  assert.equal(render(), null);
});
