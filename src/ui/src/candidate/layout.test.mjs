import assert from "node:assert/strict";
import { test } from "node:test";
import {
  applyCandidateIntent,
  candidateKindLabel,
  candidateKindTitle,
  computePageStarts,
  pageRange,
} from "./layout.ts";

const items = Array.from({ length: 20 }, (_, index) => ({ id: index + 1 }));
const initial = { pageIndex: 0, selectedId: null, navigationId: 0 };
const intent = (navigation_id, nav) => ({ navigation_id, nav });

test("consecutive navigation is applied in order before the viewport is reported", () => {
  const starts = [0, 9, 18, 20];
  const one = applyCandidateIntent(initial, starts, items, intent(1, { page: { delta: 1 } }));
  const two = applyCandidateIntent(one, starts, items, intent(2, { page: { delta: 1 } }));
  assert.deepEqual(two, { pageIndex: 2, selectedId: null, navigationId: 2 });
  assert.deepEqual(items.slice(...pageRange(starts, two.pageIndex)).map((item) => item.id), [19, 20]);
  assert.equal(applyCandidateIntent(two, starts, items, intent(1, { page: { delta: -1 } })), two);
});

test("a boundary-clamped page turn still acknowledges its navigation id", () => {
  assert.deepEqual(applyCandidateIntent(initial, [0, 9, 20], items, intent(1, { page: { delta: -1 } })),
    { pageIndex: 0, selectedId: null, navigationId: 1 });
});

test("moving the highlight across a page boundary reports the new page", () => {
  assert.deepEqual(applyCandidateIntent({ ...initial, selectedId: 9 }, [0, 9, 18, 20], items,
    intent(1, { move: { delta: 1 } })), { pageIndex: 1, selectedId: 10, navigationId: 1 });
});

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

test("candidate kinds have compact visible labels and full titles", () => {
  assert.deepEqual(
    ["sentence", "word", "character"].map(candidateKindLabel),
    ["句", "词", "字"],
  );
  assert.deepEqual(
    ["sentence", "word", "character"].map(candidateKindTitle),
    ["整句候选", "词语候选", "单字候选"],
  );
});
