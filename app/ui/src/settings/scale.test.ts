import assert from "node:assert/strict";
import { test } from "node:test";
import { placeOf, sizes } from "./scale.ts";

void test("the steps grow with the size, and the last one is the most", () => {
  assert.deepEqual(sizes(64, 600), [64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 600]);
  assert.deepEqual(sizes(0, 64), [0, 4, 8, 12, 16, 20, 24, 28, 32, 40, 48, 56, 64]);
  assert.deepEqual(sizes(0, 0), [0]);
  assert.deepEqual(sizes(64, 48), [48]);
  const large = sizes(64, 128 * 1024);
  assert.equal(large.at(-1), 128 * 1024);
  assert.ok(large.length < 50);
});

void test("a size of its own has the place of its nearest neighbour", () => {
  const all = sizes(64, 512);
  assert.deepEqual(
    [16, 64, 100, 128, 5000].map((size) => all[placeOf(size, all)]),
    [64, 64, 96, 128, 512],
  );
});
