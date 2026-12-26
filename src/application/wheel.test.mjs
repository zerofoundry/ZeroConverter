import test from "node:test";
import assert from "node:assert/strict";
import { mainDial, childDial, sector, locate, nextEnabled, release, reversing, sameRest } from "./wheel.mjs";

const view = { width: 800, height: 600 };
const root = mainDial(view);

test("Submenu directions stay learned across two entry angles, return retraces the actual approach", () => {
  for (const degrees of [-20, 20]) {
    const x = root.x + Math.sin(degrees*Math.PI/180)*105;
    const y = root.y - Math.cos(degrees*Math.PI/180)*105;
    const d = childDial(view,root,{x,y},5,-180);
    assert.equal(locate(d,5,root),4);
    for(let i=0;i<4;i++){
      assert.equal(sector(d,i,5).angle,-180+(i+1)*72);
      assert.equal(locate(d,5,labelPoint(d,i,5)),i);
    }
    assert.equal(locate(d,5,{x,y:y+48}),-1);
  }
});

test("Hover tolerates tremor but resets on actual travel or a target change", () => {
  const start = { index: 1, origin: { x: 12, y: 25 } };
  assert.equal(sameRest(start, 1, { x: 15, y: 29 }), true);
  assert.equal(sameRest(start, 1, { x: 18, y: 25 }), false);
  assert.equal(sameRest(start, 2, start.origin), false);
  assert.equal(sameRest(null, 1, start.origin), false);
});

test("Only a held gesture may finish a little beyond the outer radius", () => {
  const point = { x: root.x, y: root.y - 174 };
  assert.equal(locate(root, 6, point), -1);
  assert.equal(locate(root, 6, point, true), 0);
  assert.equal(locate(root, 6, { ...point, y: root.y - 205 }, true), -1);
});
const items = [{ id: "a" }, { id: "b", disabled: true }, { id: "c" }];
const armed = { blocked: false, index: 0, id: "a" };

function labelPoint(dial, index, count) {
  const { label } = sector(dial, index, count);
  return {
    x: dial.x + (label.x - 50) * dial.size / 100,
    y: dial.y + (label.y - 50) * dial.size / 100,
  };
}

test("The primary wheel and hint stay on screen at all viewport corners", () => {
  for (const box of [view, { width: 272, height: 315 }, { width: 401.5, height: 378.25 }]) {
    for (const x of [0, box.width]) for (const y of [0, box.height]) {
      const dial = mainDial(box, { x, y });
      assert.ok(dial.x - dial.size / 2 >= 8 && dial.x + dial.size / 2 <= box.width - 8);
      assert.ok(dial.y - dial.size / 2 >= 8 && dial.y + dial.size / 2 + 40 <= box.height);
    }
  }
});

test("Every visible label points at its own item even after rotating the submenu", () => {
  for (let n = 1; n <= 7; n++) {
    for (let i = 0; i < n; i++) {
      const origin = labelPoint(root, i, n);
      assert.equal(locate(root, n, origin), i);
      for (let count = 2; count <= 7; count++) {
        const child = childDial(view, root, origin, count);
        assert.equal(child.cards, null);
        assert.deepEqual([child.x, child.y], [origin.x, origin.y]);
        for (let j = 0; j < count; j++) assert.equal(locate(child, count, labelPoint(child, j, count)), j);
      }
    }
  }
});

test("Return is aligned with the previous origin in every direction", () => {
  for (let i = 0; i < 6; i++) {
    const child = childDial(view, root, labelPoint(root, i, 6), 5);
    assert.equal(locate(child, 5, child), -1);
    assert.equal(locate(child, 5, root), 4);
  }
  assert.equal(locate(root, 6, root), -1);
  assert.equal(locate(root, 6, { x: 0, y: 0 }), -1);
  assert.equal(locate(root, 0, root), -1);
});

test("At every edge the fan stays within the viewport and all cards are reachable", () => {
  for (const box of [view, { width: 300, height: 330 }]) {
    for (const x of [8, box.width - 8]) for (const y of [8, box.height / 2, box.height - 8]) {
      const dial = childDial(box, mainDial(box), { x, y }, 7);
      assert.equal(dial.x, x);
      assert.equal(dial.y, y);
      assert.equal(dial.cards.length, 7);
      dial.cards.forEach((card, i) => {
        assert.ok(card.x - 38 >= 0 && card.x + 38 <= box.width);
        assert.ok(card.y - card.height / 2 >= 0 && card.y + card.height / 2 <= box.height);
        assert.equal(locate(dial, 7, card), i);
      });
    }
  }
});

test("Dragging toward any edge item does not trigger an early reversal", () => {
  for (const box of [view, { width: 320, height: 400 }]) {
    const parent = mainDial(box);
    for (const x of [8, box.width / 2, box.width - 8]) for (const y of [8, box.height / 2, box.height - 8]) {
      for (let count = 2; count <= 7; count++) {
        const dial = childDial(box, parent, { x, y }, count);
        if (!dial.cards) continue;
        assert.equal(reversing(dial, count, parent), true);
        for (const card of dial.cards.slice(0, -1)) {
          for (let step = 1; step <= 24; step++) {
            const p = { x: x + (card.x - x) * step / 24, y: y + (card.y - y) * step / 24 };
            assert.equal(reversing(dial, count, p), false);
          }
        }
      }
    }
  }
});

test("Keyboard navigation skips disabled slots, wraps and copes with no available action", () => {
  assert.equal(nextEnabled(items, -1, 1), 0);
  assert.equal(nextEnabled(items, -1, -1), 2);
  assert.equal(nextEnabled(items, 0, 1), 2);
  assert.equal(nextEnabled(items, 2, 1), 0);
  assert.equal(nextEnabled(items, 0, -1), 2);
  assert.equal(nextEnabled([items[1]], 0, 1), -1);
  assert.equal(nextEnabled([], -1, 1), -1);
});

test("Releasing on the hub, outside, after a reverse, or with a stale target never chooses", () => {
  assert.equal(release(armed, -1, items, false), "none");
  assert.equal(release(armed, 2, items, false), "none");
  assert.equal(release({ ...armed, blocked: true }, 0, items, false), "none");
  assert.equal(release(armed, 0, [items[2]], false), "none");
  assert.equal(release({ ...armed, index: 1, id: "b" }, 1, items, false), "none");
  assert.equal(release({ ...armed, index: 2 }, 2, items, true), "back");
});

test("Quick choices have a default, while groups cannot accidentally run one", () => {
  const quick = { id: "a", children: items };
  assert.equal(release(armed, 0, [quick], false), "choose");
  assert.equal(release(armed, 0, [{ ...quick, openOnClick: true }], false), "open");
  assert.equal(release(armed, 0, [{ ...quick, openOnClick: true, children: [] }], false), "none");
});

test("Every wheel size keeps the wheel and a full submenu inside the 680 px window", () => {
  const box = { width: 680, height: 680 };
  for (const scale of [0.85, 1, 1.15, 1.3]) {
    const dial = mainDial(box, undefined, scale);
    assert.equal(dial.size, 314 * scale);
    // A submenu opened at a label of a wheel in the middle stays a full circle.
    for (let i = 0; i < 5; i++) {
      const a = i * 72 * Math.PI / 180;
      const at = { x: dial.x + Math.sin(a) * dial.size * .35, y: dial.y - Math.cos(a) * dial.size * .35 };
      const child = childDial(box, dial, at, 6, undefined, scale);
      assert.equal(child.cards, null, `scale ${scale}, slice ${i}`);
      assert.equal(child.size, 268 * scale);
    }
  }
});
