import assert from "node:assert/strict";
import { test } from "node:test";
import {
  applyCandidateIntent,
  candidateListBudget,
  candidateKindLabel,
  candidateKindTitle,
  computePageStarts,
  pageRange,
  sameCandidateWindowGeometry,
  updateCandidateWindowLimits,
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

test("the available work-area width reduces the candidate count per page", () => {
  const wideBudget = candidateListBudget(900);
  const narrowBudget = candidateListBudget(420);
  const widths = [150, 150, 150, 150];

  assert.ok(wideBudget > narrowBudget);
  assert.ok(computePageStarts(widths, wideBudget).length < computePageStarts(widths, narrowBudget).length);
  assert.deepEqual(computePageStarts([500, 150], narrowBudget), [0, 1, 2]);
});

test("candidate window limits remain stable until a current display response arrives", () => {
  const current = { maxWindowWidth: 1_200, maxWindowHeight: 800 };

  assert.equal(updateCandidateWindowLimits(current, null, true), current);
  assert.equal(
    updateCandidateWindowLimits(current, { maxWindowWidth: 320, maxWindowHeight: 360 }, false),
    current,
  );
  assert.equal(
    updateCandidateWindowLimits(current, { maxWindowWidth: 1_200, maxWindowHeight: 800 }, true),
    current,
  );
  assert.deepEqual(
    updateCandidateWindowLimits(current, { maxWindowWidth: 700, maxWindowHeight: 600 }, true),
    { maxWindowWidth: 700, maxWindowHeight: 600 },
  );
});

test("identical candidate geometry is deduplicated while anchor or limits changes are retained", () => {
  const geometry = {
    width: 480,
    height: 92,
    anchor: { left: 100, top: 200, right: 120, bottom: 220 },
    limits: { maxWindowWidth: 1_200, maxWindowHeight: 800 },
  };

  assert.equal(sameCandidateWindowGeometry(geometry, { ...geometry }), true);
  assert.equal(sameCandidateWindowGeometry(null, geometry), false);
  assert.equal(sameCandidateWindowGeometry(geometry, { ...geometry, width: 500 }), false);
  assert.equal(sameCandidateWindowGeometry(geometry, {
    ...geometry,
    anchor: { ...geometry.anchor, left: 1_920, right: 1_940 },
  }), false);
  assert.equal(sameCandidateWindowGeometry(geometry, {
    ...geometry,
    limits: { ...geometry.limits, maxWindowWidth: 900 },
  }), false);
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
