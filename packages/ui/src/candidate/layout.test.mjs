import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { installUiDom, loadUiModule } from "../test-support.mjs";

const navFixture = JSON.parse(
  readFileSync(new URL("../../../../tests/fixtures/candidate-navigation.json", import.meta.url), "utf8"),
);

test("candidate navigation matches tests/fixtures/candidate-navigation.json contract", async () => {
  const dom = installUiDom({ tauri: false });
  try {
    const layout = await loadUiModule("src/candidate/layout.ts");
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

    // Stale or repeated navigation_id must be ignored.
    const stale = layout.applyCandidateIntent(nav, starts, candidates, {
      navigation_id: nav.navigationId,
      nav: { move: { delta: 1 } },
    });
    assert.deepEqual(stale, nav);
  } finally {
    await dom.cleanup();
  }
});

test("page breaking, tail extension, re-paging, and LRU row width cache", async () => {
  const dom = installUiDom({ tauri: false });
  try {
    const layout = await loadUiModule("src/candidate/layout.ts");

    // Break pages by width budget (60px -> 1 row of 35px fits, 2 rows of 35px exceed after gap).
    const startsByWidth = layout.computePageStarts([35, 35, 35], 60, 7);
    assert.deepEqual(startsByWidth, [0, 1, 2, 3]);

    // Break pages by candidatesPerPage limit even when width allows more.
    const startsByCount = layout.computePageStarts([20, 20, 20, 20, 20], 500, 2);
    assert.deepEqual(startsByCount, [0, 2, 4, 5]);

    assert.deepEqual(layout.computeVerticalPageStarts(0, 360, 9), []);
    assert.deepEqual(layout.computeVerticalPageStarts(9, 720, 9), [0, 8, 9], "respects the native height cap");
    assert.deepEqual(layout.computeVerticalPageStarts(9, 359, 9), [0, 7, 9]);
    assert.deepEqual(layout.computeVerticalPageStarts(9, 300, 9), [0, 6, 9]);
    assert.deepEqual(layout.computeVerticalPageStarts(9, 360, 7), [0, 7, 9]);
    assert.deepEqual(layout.computeVerticalPageStarts(3, 360, 1), [0, 1, 2, 3]);

    // Extending appended rows keeps prior page breaks unchanged and extends only the tail.
    const extended = layout.extendPageStarts([0, 2, 3], [20, 20, 20, 20, 20], 500, 2);
    assert.deepEqual(extended, [0, 2, 4, 5]);

    // Preserving highlight across layout change updates pageIndex to follow selectedId.
    const items = [10, 20, 30, 40].map((id) => ({ id, text: `c${id}`, annotation: null }));
    const rePaged = layout.candidateNavigationForLayout(
      { revision: 1, selected_id: 10, visible: true, selectable: true, anchor: { left: 0, top: 0, right: 0, bottom: 0 }, candidates: items },
      [0, 2, 4],
      { pageIndex: 0, selectedId: 30, navigationId: 4 },
      true,
    );
    assert.equal(rePaged.pageIndex, 1);
    assert.equal(rePaged.selectedId, 30);
    assert.equal(rePaged.navigationId, 4);

    // LRU row width cache evicts oldest untouched entry and keeps recently touched entry.
    const cache = new layout.CandidateRowWidths(2);
    cache.set("a", 10);
    cache.set("b", 20);
    assert.equal(cache.get("a"), 10); // touches "a" so "b" is LRU
    cache.set("c", 30);
    assert.equal(cache.get("b"), undefined);
    assert.equal(cache.get("a"), 10);
    assert.equal(cache.get("c"), 30);
  } finally {
    await dom.cleanup();
  }
});

test("candidate geometry changes when the display work-area origin changes", async () => {
  const dom = installUiDom({ tauri: false });
  try {
    const layout = await loadUiModule("src/candidate/layout.ts");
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
        limits: {
          ...geometry.limits,
          displayBounds: { left: 1920, top: 0, right: 3840, bottom: 1080 },
        },
      }),
      false,
    );
  } finally {
    await dom.cleanup();
  }
});
