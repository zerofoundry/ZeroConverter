import test from "node:test";
import assert from "node:assert/strict";
import { pageSet, rangeText } from "./pageRange.mjs";

test("a typed range becomes pages within the document and back", () => {
  assert.deepEqual([...pageSet("1, 3-5", 10)], [1, 3, 4, 5]);
  assert.deepEqual([...pageSet("5-3, 9-20, x", 10)], [3, 4, 5, 9, 10]);
  assert.equal(rangeText(new Set([5, 1, 3, 4, 7])), "1, 3-5, 7");
  assert.equal(rangeText([]), "");
});
