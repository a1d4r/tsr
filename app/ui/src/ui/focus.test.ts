import assert from "node:assert/strict";
import { test } from "node:test";
import type { Box, Direction } from "./focus.ts";
import { nearest } from "./focus.ts";

const box = (left: number, top: number, width: number, height: number): Box => ({ left, top, right: left + width, bottom: top + height });

void test("arrows walk a grid of cards with a button on each", () => {
  const boxes = {
    search: box(0, 0, 320, 40),
    first: box(0, 50, 100, 150),
    more: box(60, 55, 35, 35),
    second: box(110, 50, 100, 150),
    third: box(220, 50, 100, 150),
    below: box(0, 210, 100, 150),
  };
  const walk = (from: keyof typeof boxes, to: Direction): string | undefined => {
    const others = Object.entries(boxes).filter(([name]) => name !== from);
    const at = nearest(
      boxes[from],
      others.map(([, other]) => other),
      to,
    );
    return others[at]?.[0];
  };
  assert.equal(walk("search", "ArrowDown"), "first");
  assert.equal(walk("first", "ArrowRight"), "more");
  assert.equal(walk("more", "ArrowRight"), "second");
  assert.equal(walk("more", "ArrowLeft"), "first");
  assert.equal(walk("third", "ArrowLeft"), "second");
  assert.equal(walk("first", "ArrowDown"), "below");
  assert.equal(walk("below", "ArrowUp"), "first");
  assert.equal(walk("third", "ArrowRight"), undefined);
});
