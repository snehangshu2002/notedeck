// Where a drawing opens (ui-wasm/src/viewers/canvas_glue.js).
import assert from "node:assert/strict";
import { test } from "node:test";
import { openingView } from "../../ui-wasm/src/viewers/canvas_glue.js";

const rect = (x, y, w = 200, h = 100) => ({ type: "rect", x, y, w, h });
const [W, H] = [1000, 700];

/** Whether all of an item is inside the window. */
function inside(view, it) {
  const x = it.x * view.zoom + view.panX;
  const y = it.y * view.zoom + view.panY;
  return x >= 0 && y >= 0 && x + it.w * view.zoom <= W && y + it.h * view.zoom <= H;
}

test("a drawing that can be seen opens as before", () => {
  const origin = { panX: 0, panY: 0, zoom: 1 };
  assert.deepEqual(openingView([], W, H), origin);
  assert.deepEqual(openingView([rect(100, 100)], W, H), origin);
  assert.deepEqual(openingView([rect(100, 100), rect(9000, 9000)], W, H), origin);
  assert.deepEqual(openingView([rect(5000, 0)], 0, 0), origin);
});

test("a drawing out of view is brought into it", () => {
  for (const items of [[rect(3000, 2000)], [rect(-900, -700)], [rect(996, 50)], [rect(3000, 2000), rect(5000, 4000)]]) {
    const view = openingView(items, W, H);
    assert.ok(items.every((it) => inside(view, it)), JSON.stringify(view));
    assert.ok(view.zoom <= 1);
  }
  assert.equal(openingView([rect(3000, 2000)], W, H).zoom, 1);
});

test("parts too far apart for the smallest zoom: the first is shown", () => {
  const items = [rect(-50000, -30000), rect(60000, 40000)];
  assert.ok(inside(openingView(items, W, H), items[0]));
});
