import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { planTargets, commonTargets, assignTarget, conversionOptions } from "./batchTargets.mjs";
import { quickTargets } from "./quickTargets.mjs";
const caps = JSON.parse(readFileSync(new URL("./fixtures/capabilities.json", import.meta.url)));
const pictures = Array.from({ length: 10 }, (_, i) => ({
  id: String(i),
  kind: "image",
  status: "Ready",
  extension: "png",
}));
const plan = (files, format = "webp") => planTargets(caps, files, format, {}, false);
test("ten inputs, one batch, three targets and independent defaults", () => {
  let files = assignTarget(pictures, plan(pictures).rows, new Set(["2", "5", "7"]), "jpg");
  files = assignTarget(files, plan(files).rows, new Set(["0"]), "ico");
  const { rows, groups, custom } = plan(files);
  assert.deepEqual(
    [...rows.values()].map((x) => x.target),
    ["ico", "webp", "jpg", "webp", "webp", "jpg", "webp", "jpg", "webp", "webp"],
  );
  assert.equal(custom, 4);
  assert.equal(groups.length, 3);
  const changed = plan(files, "avif");
  assert.equal(changed.rows.get("2").target, "jpg");
  assert.equal(changed.rows.get("1").target, "avif");
  files = assignTarget(files, changed.rows, new Set(["2"]), "");
  assert.equal(plan(files, "avif").rows.get("2").target, "avif");
  assert.equal(pictures[0].targetOverride, undefined);
});
test("mixed families retain the backend routes, never silently drop incompatible items", () => {
  const files = [
    pictures[1],
    { ...pictures[2], extension: "svg" },
    { ...pictures[3], kind: "audio", extension: "wav" },
    { ...pictures[4], status: "Error" },
  ];
  const { rows } = planTargets(caps, files, "", { image: "jpg", audio: "flac" }, true);
  assert.equal(rows.get("3").target, "flac");
  assert.equal(rows.has("4"), false);
  assert(!commonTargets(rows, new Set(["1", "2"])).includes("pdf"));
  assert.equal(assignTarget(files, rows, new Set(["1", "2"]), "pdf"), files);
  assert.deepEqual(commonTargets(rows, new Set(["1", "3"])), []);
  assert.equal(plan([{ ...files[0], targetOverride: "fake" }]).rows.get("1").valid, false);
});
test("ICO limits are local to the icon and wheel never submits unbounded ICO", () => {
  const values = { image: { resize_mode: "max_width", resize_width: 760 }, "image:ico": { ico_crop: true } };
  const ico = conversionOptions(caps, "image", "ico", values, 128);
  assert.deepEqual(ico, { ico_crop: true, resize_mode: "fit_box", resize_width: 128, resize_height: 128 });
  const jpg = conversionOptions(caps, "image", "jpg", values);
  assert.equal(jpg.resize_width, 760);
  assert.equal(jpg.ico_crop, undefined);
  const { actions } = quickTargets(
    caps,
    [{ ...pictures[0], probe_status: "Recognized" }],
    false,
    "More",
    "Lossless",
  );
  assert.equal(actions.get("ico").options.resize_width, 256);
  assert.equal(actions.get("ico").options.resize_height, 256);
});
