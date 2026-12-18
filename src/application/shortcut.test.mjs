import test from "node:test";
import assert from "node:assert/strict";
import { dragKeyOf, shortcutOf } from "./shortcut.mjs";

const press = (keyCode, ...held) =>
  shortcutOf({
    keyCode,
    ctrlKey: held.includes("ctrl"),
    altKey: held.includes("alt"),
    shiftKey: held.includes("shift"),
    metaKey: held.includes("meta"),
  });

test("a shortcut lists its keys in one fixed order", () => {
  assert.equal(press(81, "alt"), "Alt+Q");
  assert.equal(press(86, "shift", "alt", "ctrl"), "Ctrl+Alt+Shift+V");
  assert.equal(press(49, "ctrl"), "Ctrl+1");
  assert.equal(press(120), "F9");
});

test("the drag key is one plain key", () => {
  const drag = (keyCode, ...held) =>
    dragKeyOf({ keyCode, ctrlKey: held.includes("ctrl"), altKey: held.includes("alt"), shiftKey: held.includes("shift"), metaKey: false });
  assert.equal(drag(32), "Space");
  assert.equal(drag(75), "K");
  assert.equal(drag(113), "F2");
  assert.equal(drag(32, "ctrl"), "");
  assert.equal(drag(16, "shift"), "");
  assert.equal(drag(27), "");
});

test("keys that would break typing or Windows itself are refused", () => {
  assert.equal(press(81), "");
  assert.equal(press(81, "shift"), "");
  assert.equal(press(18, "alt"), "");
  assert.equal(press(115, "alt"), "");
  assert.equal(press(81, "meta", "alt"), "");
  assert.equal(press(13, "alt"), "");
});
