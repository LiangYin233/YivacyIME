import assert from "node:assert/strict";
import { test } from "node:test";
import { readFileSync } from "node:fs";
import {
  applyCandidateIntent,
  CandidateRowWidths,
  candidateNavigationForLayout,
  candidateListBudget,
  candidateLimitsContainAnchor,
  candidatePresentation,
  CANDIDATE_METRICS,
  computePageStarts,
  extendPageStarts,
  initialCandidateNavigation,
  pageRange,
  sameCandidateViewport,
  sameCandidateWindowGeometry,
  updateCandidateWindowLimits,
} from "./layout.ts";

const candidateStyles = readFileSync(
  new URL("../styles/_candidate.scss", import.meta.url),
  "utf8",
);

/** Reads one px declaration of a top-level rule in the candidate stylesheet. */
function stylesheetPixels(selector, property, token = 0) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const rule = candidateStyles.match(new RegExp(`^${escaped} \\{([^}]*)`, "m"));
  const value = rule?.[1].match(new RegExp(`(?:^|;)\\s*${property}:\\s*([^;]+)`));
  assert.ok(value, `missing ${selector} { ${property} } in _candidate.scss`);
  const pixels = value[1].trim().split(" ")[token];
  assert.match(pixels, /^-?\d+px$/, `${selector} { ${property} }`);
  return Number.parseInt(pixels, 10);
}

const items = Array.from({ length: 20 }, (_, index) => ({ id: index + 1 }));
const initial = { pageIndex: 0, selectedId: null, navigationId: 0 };
const intent = (navigation_id, nav) => ({ navigation_id, nav });
const snapshot = {
  selected_id: null,
  visible: true,
  selectable: true,
  anchor: { left: 100, top: 200, right: 120, bottom: 220 },
  candidates: items,
};
const limits = { maxWindowWidth: 1_200, maxWindowHeight: 800 };

test("candidate navigation matches the shared TSF and IPC contract", () => {
  const fixture = JSON.parse(readFileSync(new URL("../../../../tests/fixtures/candidate-navigation.json", import.meta.url), "utf8"));
  const { snapshot, initial, steps } = fixture;
  const starts = [...initial.page_starts, snapshot.candidates.length];
  let navigation = initialCandidateNavigation(snapshot, starts);
  for (const { intent, expected } of steps) {
    navigation = applyCandidateIntent(navigation, starts, snapshot.candidates, intent);
    const [start, end] = pageRange(starts, navigation.pageIndex);
    assert.deepEqual({
      page_starts: starts.slice(0, -1),
      navigation_id: navigation.navigationId,
      page_index: navigation.pageIndex,
      visible_ids: snapshot.candidates.slice(start, end).map(({ id }) => id),
      selected_id: navigation.selectedId,
    }, expected);
  }
});

test("cached limits follow the anchor display and notice a moved work area", () => {
  const current = { ...limits, displayBounds: {left:0,top:0,right:1200,bottom:800} };
  assert.equal(candidateLimitsContainAnchor(current,snapshot.anchor),true);
  assert.equal(candidateLimitsContainAnchor(current,{left:1300,top:10,right:1301,bottom:30}),false);
  assert.equal(candidateLimitsContainAnchor(current,{left:0,top:0,right:0,bottom:0}),false);
  const moved = { ...current, displayBounds:{left:1200,top:0,right:2400,bottom:800} };
  assert.equal(updateCandidateWindowLimits(current,moved),moved);
});

test("host selection maps to its measured page and stale ids clear the highlight", () => {
  const starts = [0, 3, 10, 20];
  assert.deepEqual(initialCandidateNavigation({ ...snapshot, selected_id: 9 }, starts), {
    pageIndex: 1, selectedId: 9, navigationId: 0,
  });
  assert.deepEqual(initialCandidateNavigation({ ...snapshot, selected_id: 11 }, starts), {
    pageIndex: 2, selectedId: 11, navigationId: 0,
  });
  assert.deepEqual(initialCandidateNavigation({ ...snapshot, selected_id: 999 }, starts), initial);
});

test("anchor-only layout changes keep the highlighted candidate and remap its page", () => {
  const current = { pageIndex: 2, selectedId: 12, navigationId: 8 };
  const sameCandidates = { ...snapshot, anchor: { left: 1_920, top: 50, right: 1_940, bottom: 70 } };

  assert.deepEqual(candidateNavigationForLayout(sameCandidates, [0, 5, 10, 20], current, true), {
    pageIndex: 2, selectedId: 12, navigationId: 8,
  });
  assert.deepEqual(candidateNavigationForLayout(sameCandidates, [0, 10, 20], {
    pageIndex: 1, selectedId: null, navigationId: 9,
  }, true), { pageIndex: 0, selectedId: null, navigationId: 9 });
  assert.deepEqual(candidateNavigationForLayout({ ...sameCandidates, selected_id: 3 }, [0, 5, 10, 20], current, false), {
    pageIndex: 0, selectedId: 3, navigationId: 0,
  });
});

test("a layout whose candidates lost the highlight restores the snapshot's default one", () => {
  const firstOpen = { pageIndex: 0, selectedId: null, navigationId: 0 };
  assert.deepEqual(candidateNavigationForLayout({ ...snapshot, selected_id: 1 }, [0, 7, 14, 20], firstOpen, true), {
    pageIndex: 0, selectedId: 1, navigationId: 0,
  });

  const refreshed = { ...snapshot, selected_id: 15, candidates: items.slice(14) };
  assert.deepEqual(candidateNavigationForLayout(refreshed, [0, 2], {
    pageIndex: 1, selectedId: 9, navigationId: 4,
  }, true), { pageIndex: 0, selectedId: 15, navigationId: 4 });
});

test("empty and hidden snapshots never produce a candidate surface", () => {
  for (const pending of [
    { ...snapshot, selectable: false, candidates: [] },
    { ...snapshot, candidates: [] },
    { ...snapshot, visible: false },
  ]) {
    assert.equal(candidatePresentation(pending, { candidates: pending.candidates, limits, candidatesPerPage: 7, starts: [0, 1] }, limits, initial), null);
  }
});

test("a nonempty surface waits for pagination of the current snapshot and limits", () => {
  const layout = { candidates: snapshot.candidates, limits, candidatesPerPage: 7, starts: [0, 7, 14, 20] };
  assert.equal(candidatePresentation(snapshot, null, limits, initial), null);
  assert.equal(candidatePresentation(snapshot, { ...layout, starts: [] }, limits, initial), null);
  assert.notEqual(candidatePresentation({ ...snapshot, selectable: false }, layout, limits, initial), null);
  assert.equal(candidatePresentation({ ...snapshot, candidates: [...snapshot.candidates] }, layout, limits, initial), null);
  assert.equal(candidatePresentation(snapshot, layout, { ...limits }, initial), null);
  assert.deepEqual(candidatePresentation(snapshot, layout, limits, initial), { ...layout, snapshot, navigation: initial });
});

test("a complete presentation retains the current page and highlight for exit", () => {
  const navigation = { pageIndex: 1, selectedId: 12, navigationId: 3 };
  const layout = { candidates: snapshot.candidates, limits, candidatesPerPage: 7, starts: [0, 7, 14, 20] };
  const presented = candidatePresentation(snapshot, layout, limits, navigation);
  assert.deepEqual(presented.navigation, navigation);
  assert.deepEqual(presented.snapshot.candidates.slice(...pageRange(presented.starts, presented.navigation.pageIndex)), items.slice(7, 14));
  const retained = { ...snapshot, selectable: false };
  assert.equal(candidatePresentation(retained, layout, limits, initial).snapshot.selectable, false);
});

test("consecutive navigation is applied in order before the viewport is reported", () => {
  const starts = [0, 7, 14, 20];
  const first = { ...initial, selectedId: 1 };
  const one = applyCandidateIntent(first, starts, items, intent(1, { page: { delta: 1 } }));
  const two = applyCandidateIntent(one, starts, items, intent(2, { page: { delta: 1 } }));
  assert.deepEqual(one, { pageIndex: 1, selectedId: 8, navigationId: 1 });
  assert.deepEqual(two, { pageIndex: 2, selectedId: 15, navigationId: 2 });
  assert.deepEqual(items.slice(...pageRange(starts, two.pageIndex)).map((item) => item.id), [15, 16, 17, 18, 19, 20]);
  assert.equal(applyCandidateIntent(two, starts, items, intent(1, { page: { delta: -1 } })), two);
});

test("a boundary-clamped page turn acknowledges its navigation id and keeps the highlight", () => {
  assert.deepEqual(applyCandidateIntent({ ...initial, selectedId: 1 }, [0, 7, 14, 20], items,
    intent(1, { page: { delta: -1 } })), { pageIndex: 0, selectedId: 1, navigationId: 1 });
});

test("a page turn highlights the first candidate of the shown page", () => {
  const starts = [0, 7, 14, 20];
  assert.deepEqual(applyCandidateIntent({ ...initial, pageIndex: 1, selectedId: 12 }, starts, items,
    intent(1, { page: { delta: -1 } })), { pageIndex: 0, selectedId: 1, navigationId: 1 });
  assert.deepEqual(applyCandidateIntent({ ...initial, pageIndex: 1, selectedId: 12 }, starts, items,
    intent(1, { page: { delta: 1 } })), { pageIndex: 2, selectedId: 15, navigationId: 1 });
});

test("moving the highlight from the first candidate selects the second", () => {
  assert.deepEqual(applyCandidateIntent({ ...initial, selectedId: 1 }, [0, 7, 14, 20], items,
    intent(1, { move: { delta: 1 } })), { pageIndex: 0, selectedId: 2, navigationId: 1 });
});

test("moving after a page turn advances from its first row", () => {
  const starts = [0, 7, 14, 20];
  const page = applyCandidateIntent({ ...initial, selectedId: 1 }, starts, items, intent(1, { page: { delta: 1 } }));
  assert.deepEqual(applyCandidateIntent(page, starts, items, intent(2, { move: { delta: 1 } })),
    { pageIndex: 1, selectedId: 9, navigationId: 2 });
});

test("moving the highlight across a page boundary reports the new page", () => {
  assert.deepEqual(applyCandidateIntent({ ...initial, selectedId: 7 }, [0, 7, 14, 20], items,
    intent(1, { move: { delta: 1 } })), { pageIndex: 1, selectedId: 8, navigationId: 1 });
});

test("multi-step moves retain the full distance across page boundaries", () => {
  const starts = [0, 7, 14, 20];
  assert.deepEqual(applyCandidateIntent({ ...initial, selectedId: 7 }, starts, items,
    intent(1, { move: { delta: 2 } })), { pageIndex: 1, selectedId: 9, navigationId: 1 });
  assert.deepEqual(applyCandidateIntent({ ...initial, pageIndex: 1, selectedId: 8 }, starts, items,
    intent(1, { move: { delta: -2 } })), { pageIndex: 0, selectedId: 6, navigationId: 1 });
  assert.deepEqual(applyCandidateIntent({ ...initial, selectedId: 2 }, starts, items,
    intent(1, { move: { delta: 15 } })), { pageIndex: 2, selectedId: 17, navigationId: 1 });
  assert.deepEqual(applyCandidateIntent({ ...initial, pageIndex: 2, selectedId: 19 }, starts, items,
    intent(1, { move: { delta: -16 } })), { pageIndex: 0, selectedId: 3, navigationId: 1 });
});

test("multi-step moves clamp to the candidate list ends", () => {
  const starts = [0, 7, 14, 20];
  assert.deepEqual(applyCandidateIntent({ ...initial, selectedId: 2 }, starts, items,
    intent(1, { move: { delta: -5 } })), { pageIndex: 0, selectedId: 1, navigationId: 1 });
  assert.deepEqual(applyCandidateIntent({ ...initial, pageIndex: 2, selectedId: 19 }, starts, items,
    intent(1, { move: { delta: 5 } })), { pageIndex: 2, selectedId: 20, navigationId: 1 });
});

test("short candidates are split into pages of at most seven rows", () => {
  const starts = computePageStarts(Array.from({ length: 20 }, () => 20), 10_000);

  assert.deepEqual(starts, [0, 7, 14, 20]);
  for (let page = 0; page < starts.length - 1; page += 1) {
    const [start, end] = pageRange(starts, page);
    assert.ok(end - start <= 7);
  }
});

test("extra single characters remain reachable beyond the first 64 candidates", () => {
  const candidates = Array.from({ length: 128 }, (_, index) => ({ id: index + 1 }));
  const starts = computePageStarts(candidates.map(() => 20), 10_000);
  let navigation = { ...initial, selectedId: 1 };
  const reached = new Set();
  for (let page = 0; page < starts.length - 1; page += 1) {
    const visible = candidates.slice(...pageRange(starts, navigation.pageIndex));
    assert.ok(visible.length <= 7);
    visible.forEach((candidate) => reached.add(candidate.id));
    navigation = applyCandidateIntent(navigation, starts, candidates,
      intent(page + 1, { page: { delta: 1 } }));
  }
  assert.equal(reached.size, 128);
  assert.deepEqual(candidates.slice(...pageRange(starts, navigation.pageIndex)).map((item) => item.id), [127, 128]);
  assert.equal(applyCandidateIntent(navigation, starts, candidates,
    intent(20, { move: { delta: 1 } })).selectedId, 128);
});

test("wide candidates still break pages before the seven-row limit", () => {
  assert.deepEqual(computePageStarts([40, 40, 40, 40], 83), [0, 2, 4]);
});

test("configured page sizes preserve width limits and reach the final candidate", () => {
  for (const size of [1, 5, 7, 9]) {
    const starts = computePageStarts(Array(20).fill(20), 10_000, size);
    const pages = starts.slice(0, -1).map((_, index) => pageRange(starts, index));
    assert.ok(pages.every(([start, end]) => end - start <= size));
    assert.equal(pages.at(-1)[1], 20);
    assert.equal(starts[1], size);
    assert.deepEqual(computePageStarts([40, 40, 40, 40], 83, size), size === 1 ? [0, 1, 2, 3, 4] : [0, 2, 4]);
  }
});

test("a candidate wider than the budget gets a page of its own", () => {
  assert.deepEqual(computePageStarts([120, 20, 20], 100), [0, 1, 3]);
});

test("paging metrics stay in sync with the candidate stylesheet", () => {
  assert.equal(CANDIDATE_METRICS.framePaddingX, 2 * stylesheetPixels(".candidate-frame", "padding", 1));
  assert.equal(CANDIDATE_METRICS.surfacePaddingX, 2 * stylesheetPixels(".candidate-surface", "padding", 1));
  assert.equal(CANDIDATE_METRICS.surfaceBorderX, 2 * stylesheetPixels(".candidate-surface", "border", 0));
  assert.equal(CANDIDATE_METRICS.toolbarGap, stylesheetPixels(".candidate-toolbar", "gap", 0));
  assert.equal(CANDIDATE_METRICS.pageControlsReserve, stylesheetPixels(".candidate-page-controls", "flex", 2));
  const margin = candidateStyles.match(/& \+ & \{\s*margin-left:\s*(\d+)px;/);
  assert.ok(margin, "missing `& + & { margin-left }` in _candidate.scss");
  assert.equal(CANDIDATE_METRICS.rowGap, Number(margin[1]));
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

  assert.equal(updateCandidateWindowLimits(current, null), current);
  assert.equal(
    updateCandidateWindowLimits(current, { maxWindowWidth: 1_200, maxWindowHeight: 800 }),
    current,
  );
  assert.deepEqual(
    updateCandidateWindowLimits(current, { maxWindowWidth: 700, maxWindowHeight: 600 }),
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

test("an identical viewport is deduplicated before it is reported again", () => {
  const viewport = {
    page_starts: [0, 7, 14],
    navigation_id: 3,
    page_index: 1,
    visible_ids: [8, 9, 10, 11, 12, 13, 14],
    selected_id: 9,
  };

  assert.equal(sameCandidateViewport(viewport, { ...viewport }), true);
  assert.equal(sameCandidateViewport(viewport, {
    ...viewport,
    page_starts: [...viewport.page_starts],
    visible_ids: [...viewport.visible_ids],
  }), true);
});

test("a changed page break, visible row, or highlight is a new viewport", () => {
  const viewport = {
    page_starts: [0, 7, 14],
    navigation_id: 3,
    page_index: 1,
    visible_ids: [8, 9, 10, 11, 12, 13, 14],
    selected_id: 9,
  };

  assert.equal(sameCandidateViewport(viewport, { ...viewport, page_starts: [0, 6, 14] }), false);
  assert.equal(sameCandidateViewport(viewport, { ...viewport, visible_ids: [8, 9, 10] }), false);
  assert.equal(sameCandidateViewport(viewport, { ...viewport, selected_id: 10 }), false);
});

test("recent row widths survive the next candidate list and leave by capacity", () => {
  const widths = new CandidateRowWidths(3);
  widths.set("甲", 10);
  widths.set("乙", 20);
  widths.set("丙", 30);
  assert.equal(widths.get("甲"), 10, "a measured row is reused by a later list");
  // Reading 甲 makes it the most recent entry, so 乙 is now the oldest.
  widths.set("丁", 40);
  assert.equal(widths.has("乙"), false, "the least recently used row leaves first");
  assert.equal(widths.get("甲"), 10);
  assert.equal(widths.get("丙"), 30);
  assert.equal(widths.get("丁"), 40);
  widths.clear();
  assert.equal(widths.get("甲"), undefined, "clearing drops every cached row");
});

test("appending rows keeps the page breaks the earlier list already measured", () => {
  const rows = (count, seed) => Array.from({ length: count }, (_, index) => 20 + ((index * 37 + seed) % 5) * 20);
  for (const budget of [180, 300, 10_000]) {
    for (const candidatesPerPage of [1, 3, 7]) {
      const all = rows(40, budget + candidatesPerPage);
      for (const measured of [1, 5, 13, 27, 39, 40]) {
        assert.deepEqual(
          extendPageStarts(computePageStarts(all.slice(0, measured), budget, candidatesPerPage),
            all, budget, candidatesPerPage),
          computePageStarts(all, budget, candidatesPerPage),
          `budget=${budget} perPage=${candidatesPerPage} measured=${measured}`,
        );
      }
    }
  }
  assert.deepEqual(extendPageStarts([], [30, 30], 100, 7), computePageStarts([30, 30], 100, 7));
  assert.deepEqual(extendPageStarts([0], [30, 30], 100, 7), computePageStarts([30, 30], 100, 7));
});
