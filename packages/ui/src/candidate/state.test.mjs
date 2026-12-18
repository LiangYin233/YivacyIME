import assert from "node:assert/strict";
import test from "node:test";
import { installUiDom, loadUiModule } from "../test-support.mjs";

function snapshot(overrides = {}) {
  return {
    native_revision: 1,
    snapshot_revision: 1,
    generation: 1,
    selected_id: 11,
    visible: true,
    selectable: true,
    anchor: { left: 100, top: 200, right: 120, bottom: 224 },
    candidates: [
      { id: 11, text: "一", annotation: null, actionable: true },
      { id: 12, text: "二", annotation: null, actionable: true },
      { id: 13, text: "三", annotation: null, actionable: true },
    ],
    ...overrides,
  };
}

function item(id, text) {
  return { id, text, annotation: null, actionable: true };
}

async function withReducer(run) {
  const dom = installUiDom();
  try {
    const { candidateReducer, initialCandidateState } = await loadUiModule("src/candidate/state.ts");
    await run({ candidateReducer, initialCandidateState });
  } finally {
    await dom.cleanup();
  }
}

test("candidate reducer queues state and appends until the first snapshot arrives", async () => {
  await withReducer(({ candidateReducer, initialCandidateState }) => {
    let state = initialCandidateState();
    assert.equal(state.phase, "hidden");
    assert.equal(state.snapshot.candidates.length, 0);

    const limits = { maxWindowWidth: 500, maxWindowHeight: 360 };
    state = candidateReducer(state, {
      type: "state",
      nativeRevision: 4,
      limits,
      stateUpdate: {
        visible: true,
        selectable: true,
        anchor: { left: 1, top: 2, right: 3, bottom: 4 },
      },
    });
    assert.equal(state.pendingState.native_revision, 4);
    assert.equal(state.windowLimits, limits);

    const olderState = candidateReducer(state, {
      type: "state",
      nativeRevision: 3,
      stateUpdate: { visible: false, selectable: false, anchor: snapshot().anchor },
    });
    assert.equal(olderState, state, "an older queued state cannot replace the waiting one");

    state = candidateReducer(state, {
      type: "append",
      batch: { native_revision: 5, candidates: [item(14, "四")] },
    });
    assert.deepEqual(state.pendingAppends.map((batch) => batch.native_revision), [5]);

    state = candidateReducer(state, {
      type: "snapshot",
      snapshot: snapshot({
        native_revision: 3,
        candidates: [item(11, "一"), item(12, "二")],
      }),
    });
    assert.equal(state.snapshot.native_revision, 5);
    assert.equal(state.snapshot.visible, true);
    assert.deepEqual(state.snapshot.anchor, { left: 1, top: 2, right: 3, bottom: 4 });
    assert.deepEqual(state.snapshot.candidates.map((candidate) => candidate.id), [11, 12, 14]);
    assert.equal(state.pendingState, null);
    assert.deepEqual(state.pendingAppends, []);
    assert.equal(state.windowLimits, limits);

    assert.equal(
      candidateReducer(state, { type: "snapshot", snapshot: snapshot({ native_revision: 5 }) }),
      state,
      "a snapshot at the current revision is ignored",
    );
  });
});

test("candidate reducer tracks enter, exit, and stale event guards", async () => {
  await withReducer(({ candidateReducer, initialCandidateState }) => {
    let state = initialCandidateState();
    state = candidateReducer(state, { type: "snapshot", snapshot: snapshot() });
    assert.equal(state.phase, "hidden");

    const presentation = { snapshot: state.snapshot };
    state = candidateReducer(state, { type: "surface_applied", presentation });
    assert.equal(state.phase, "entering");
    assert.equal(state.activePresentation, presentation);
    state = candidateReducer(state, { type: "finish_enter" });
    assert.equal(state.phase, "shown");

    const sameRevision = candidateReducer(state, {
      type: "state",
      nativeRevision: 1,
      stateUpdate: { visible: true, selectable: true, anchor: snapshot().anchor },
    });
    assert.equal(sameRevision, state, "a same-revision state without a hide generation is ignored");

    state = candidateReducer(state, {
      type: "state",
      nativeRevision: 2,
      hideGeneration: 9,
      stateUpdate: { visible: false, selectable: false, anchor: snapshot().anchor },
    });
    assert.equal(state.phase, "exiting");
    assert.equal(state.hideGeneration, 9);
    assert.equal(state.snapshot.native_revision, 2);

    state = candidateReducer(state, { type: "finish_exit" });
    assert.equal(state.phase, "hidden");
    assert.equal(state.exitedGeneration, 9);
    assert.equal(state.hideGeneration, null);
    assert.equal(state.activePresentation, null);
    assert.equal(candidateReducer(state, { type: "finish_exit" }), state);
  });
});

test("candidate reducer applies intents after layout and clamps page changes", async () => {
  await withReducer(({ candidateReducer, initialCandidateState }) => {
    let state = initialCandidateState();
    state = candidateReducer(state, { type: "snapshot", snapshot: snapshot() });
    assert.equal(state.navigation.selectedId, null);

    state = candidateReducer(state, {
      type: "intent",
      intent: { navigation_id: 1, nav: { move: { delta: 1 } } },
    });
    assert.equal(state.pendingIntents.length, 1);

    state = candidateReducer(state, {
      type: "layout_computed",
      preserve: false,
      layout: {
        candidates: state.snapshot.candidates,
        limits: state.windowLimits,
        direction: "horizontal",
        candidatesPerPage: 2,
        tagsKey: "",
        starts: [0, 2, 3],
      },
    });
    assert.equal(state.pendingIntents.length, 0);
    assert.equal(state.navigation.selectedId, 12);
    assert.equal(state.navigation.pageIndex, 0);
    assert.equal(state.navigation.navigationId, 1);
    assert.equal(state.animatedHighlightNavigationId, 1);

    state = candidateReducer(state, {
      type: "intent",
      intent: { navigation_id: 2, nav: { move: { delta: 1 } } },
    });
    assert.equal(state.navigation.selectedId, 13);
    assert.equal(state.navigation.pageIndex, 1);
    assert.equal(state.animatedHighlightNavigationId, null, "crossing a page does not animate");

    state = candidateReducer(state, { type: "page_change", delta: -1 });
    assert.equal(state.navigation.pageIndex, 0);
    assert.equal(state.navigation.selectedId, 11);
    assert.equal(state.navigation.navigationId, 2);

    state = candidateReducer(state, {
      type: "snapshot",
      snapshot: snapshot({
        native_revision: 3,
        selected_id: 21,
        candidates: [item(21, "甲")],
      }),
    });
    assert.equal(
      candidateReducer(state, { type: "page_change", delta: 1 }),
      state,
      "page changes wait for the shorter snapshot to be laid out",
    );

    state = candidateReducer(state, {
      type: "layout_computed",
      preserve: false,
      layout: {
        candidates: state.snapshot.candidates,
        limits: state.windowLimits,
        direction: "horizontal",
        candidatesPerPage: 2,
        tagsKey: "",
        starts: [0],
      },
    });
    assert.equal(state.navigation.selectedId, 21);
    assert.equal(state.navigation.pageIndex, 0);
    assert.equal(candidateReducer(state, { type: "page_change", delta: 1 }), state);
  });
});

test("candidate reducer extends appended candidates and resets layout on display changes", async () => {
  await withReducer(({ candidateReducer, initialCandidateState }) => {
    let state = initialCandidateState();
    state = candidateReducer(state, { type: "snapshot", snapshot: snapshot() });
    state = candidateReducer(state, {
      type: "layout_computed",
      preserve: false,
      layout: {
        candidates: state.snapshot.candidates,
        limits: state.windowLimits,
        direction: "horizontal",
        candidatesPerPage: 2,
        tagsKey: "",
        starts: [0, 2, 3],
      },
    });
    const initialCandidates = state.snapshot.candidates;

    state = candidateReducer(state, {
      type: "append",
      batch: { native_revision: 2, candidates: [item(14, "四")] },
    });
    assert.equal(state.snapshot.native_revision, 2);
    assert.deepEqual(state.snapshot.candidates.map((candidate) => candidate.id), [11, 12, 13, 14]);
    assert.equal(state.appendedFrom, initialCandidates);
    assert.equal(state.preserveNavigation, true);
    assert.equal(
      candidateReducer(state, {
        type: "append",
        batch: { native_revision: 2, candidates: [item(99, "旧")] },
      }),
      state,
      "an append at the current revision is ignored",
    );

    const beforeDisplay = state.snapshot;
    state = candidateReducer(state, {
      type: "display_changed",
      limits: { maxWindowWidth: 800, maxWindowHeight: 300 },
    });
    assert.equal(state.windowLimits.maxWindowWidth, 800);
    assert.equal(state.pageLayout, null);
    assert.equal(state.appendedFrom, null);
    assert.equal(state.preserveNavigation, true);
    assert.equal(state.cacheRevision, 1);
    assert.equal(state.geometryEpoch, 2);
    assert.equal(state.appliedGeometryResetEpoch, 1);
    assert.notEqual(state.snapshot, beforeDisplay);
    assert.deepEqual(state.snapshot, beforeDisplay);
  });
});
