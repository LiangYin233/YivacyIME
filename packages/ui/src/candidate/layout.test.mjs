import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { loadUiModule } from "../test-support.mjs";

const layout = await loadUiModule("src/candidate/layout.ts");

const navFixture = JSON.parse(
  readFileSync(new URL("../../../../tests/fixtures/candidate-navigation.json", import.meta.url), "utf8"),
);

test("candidate navigation matches tests/fixtures/candidate-navigation.json contract", () => {
  const { candidates } = navFixture.snapshot;
  const starts = [...navFixture.initial.page_starts, candidates.length];
  let nav = layout.initialCandidateNavigation(navFixture.snapshot, starts);
  const toViewport = (state) => {
    const [start, end] = layout.pageRange(starts, state.pageIndex);
    const pageCandidates = candidates.slice(start, end);
    const selectedIndex =
      state.selectedId === null || state.selectedId === undefined
        ? null
        : pageCandidates.findIndex((item) => item.id === state.selectedId);
    return {
      page_starts: starts.slice(0, -1),
      navigation_id: state.navigationId,
      page_index: state.pageIndex,
      generation: navFixture.snapshot.generation,
      selected_index: selectedIndex === -1 ? null : selectedIndex,
    };
  };

  assert.deepEqual(toViewport(nav), navFixture.initial);
  for (const step of navFixture.steps) {
    nav = layout.applyCandidateIntent(nav, starts, candidates, step.intent);
    assert.deepEqual(toViewport(nav), step.expected, `step navigation_id=${step.intent.navigation_id}`);
  }

  assert.deepEqual(
    layout.applyCandidateIntent(nav, starts, candidates, {
      navigation_id: nav.navigationId,
      nav: { move: { delta: 1 } },
    }),
    nav,
  );
});

test("page breaks, tail extension, repagination, and display-origin changes stay consistent", () => {
  assert.deepEqual(layout.computePageStarts([35, 35, 35], 60, 7), [0, 1, 2, 3]);
  assert.deepEqual(layout.computePageStarts([20, 20, 20, 20, 20], 500, 2), [0, 2, 4, 5]);
  assert.deepEqual(layout.computeVerticalPageStarts(0, 360, 9), []);
  assert.deepEqual(layout.computeVerticalPageStarts(9, 720, 9), [0, 8, 9]);
  assert.deepEqual(layout.computeVerticalPageStarts(9, 359, 9), [0, 7, 9]);
  assert.deepEqual(layout.computeVerticalPageStarts(3, 360, 1), [0, 1, 2, 3]);
  assert.deepEqual(layout.extendPageStarts([0, 2, 3], [20, 20, 20, 20, 20], 500, 2), [0, 2, 4, 5]);

  const items = [10, 20, 30, 40].map((id) => ({ id, text: `c${id}`, annotation: null }));
  const rePaged = layout.candidateNavigationForLayout(
    {
      revision: 1,
      selected_id: 10,
      visible: true,
      selectable: true,
      anchor: { left: 0, top: 0, right: 0, bottom: 0 },
      candidates: items,
    },
    [0, 2, 4],
    { pageIndex: 0, selectedId: 30, navigationId: 4 },
    true,
  );
  assert.deepEqual(
    { pageIndex: rePaged.pageIndex, selectedId: rePaged.selectedId, navigationId: rePaged.navigationId },
    { pageIndex: 1, selectedId: 30, navigationId: 4 },
  );

  const geometry = {
    width: 320,
    height: 91,
    anchor: { left: 100, top: 200, right: 120, bottom: 224 },
    limits: {
      displayBounds: { left: 0, top: 0, right: 1920, bottom: 1080 },
      maxWindowWidth: 1920,
      maxWindowHeight: 1080,
    },
  };
  assert.equal(layout.sameCandidateWindowGeometry(geometry, geometry), true);
  assert.equal(
    layout.sameCandidateWindowGeometry(geometry, {
      ...geometry,
      limits: { ...geometry.limits, displayBounds: { left: 1920, top: 0, right: 3840, bottom: 1080 } },
    }),
    false,
  );
});
