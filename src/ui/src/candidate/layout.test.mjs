import assert from "node:assert/strict";
import { test } from "node:test";
import { computePageStarts, pageRange } from "./layout.ts";

test("short candidates are split into pages of at most nine rows", () => {
  const starts = computePageStarts(Array.from({ length: 20 }, () => 20), 10_000);

  assert.deepEqual(starts, [0, 9, 18, 20]);
  for (let page = 0; page < starts.length - 1; page += 1) {
    const [start, end] = pageRange(starts, page);
    assert.ok(end - start <= 9);
  }
});

test("wide candidates still break pages before the nine-row limit", () => {
  assert.deepEqual(computePageStarts([40, 40, 40, 40], 83), [0, 2, 4]);
});

test("a candidate wider than the budget gets a page of its own", () => {
  assert.deepEqual(computePageStarts([120, 20, 20], 100), [0, 1, 3]);
});
