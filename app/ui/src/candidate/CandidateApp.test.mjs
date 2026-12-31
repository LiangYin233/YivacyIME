import assert from "node:assert/strict";
import test from "node:test";
import { act } from "react";
import {
  createDefaultCandidateUi,
  flushUi,
  installUiDom,
  loadUiModule,
  mountReact,
} from "../test-support.mjs";

const primarySurface = ".candidate-frame:not(.candidate-stage) > .candidate-surface";

function snapshotPayload(overrides = {}) {
  return {
    native_revision: 1,
    snapshot_revision: 1,
    generation: 1,
    selected_id: 11,
    visible: true,
    selectable: true,
    anchor: { left: 100, top: 200, right: 120, bottom: 224 },
    limits: {
      displayBounds: { left: 0, top: 0, right: 1920, bottom: 1080 },
      maxWindowWidth: 1064,
      maxWindowHeight: 360,
    },
    candidates: [
      { id: 11, text: "一", annotation: null, actionable: true },
      { id: 12, text: "二", annotation: "序", actionable: true },
      { id: 13, text: "三", annotation: null, actionable: true },
    ],
    ...overrides,
  };
}

async function emit(dom, event, payload) {
  await act(async () => dom.bridge.emit(event, payload));
  await flushUi(4);
}

async function mouse(row, type, init = {}) {
  const event = new row.ownerDocument.defaultView.MouseEvent(type, { bubbles: true, cancelable: true, ...init });
  await act(async () => row.dispatchEvent(event));
  await flushUi(2);
  return event;
}

async function withApp({ uiConfig = {}, handler, rect, setup } = {}, run) {
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      const result = await handler?.(cmd, args);
      if (result !== undefined) return result;
      if (cmd === "candidate_get_preferences") {
        return {
          candidate_ui: { ...createDefaultCandidateUi(), candidates_per_page: 3, enter_ms: 0, exit_ms: 10, ...uiConfig },
          candidate_tags: { gram: true, user: true, onnx: true, correction: true },
        };
      }
      if (cmd === "candidate_content_size") return true;
      if (cmd === "candidate_timing_enabled") return false;
      if (cmd === "get_candidate_snapshot") return null;
      return undefined;
    },
  });
  try {
    dom.window.Element.prototype.getBoundingClientRect = rect ?? function mockRect() {
      if (this.classList?.contains("candidate-row")) {
        return { width: 90, height: 32, top: 0, left: 0, right: 90, bottom: 32 };
      }
      return { width: 280, height: 42, top: 0, left: 0, right: 280, bottom: 42 };
    };
    setup?.(dom);
    const React = await import("react");
    const { CandidateApp, CANDIDATE_MENU_DWELL_MS } = await loadUiModule("src/candidate/CandidateApp.tsx");
    const mounted = await mountReact(React.createElement(CandidateApp));
    try {
      await run({
        dom,
        mounted,
        dwellMs: CANDIDATE_MENU_DWELL_MS,
        primary: () => mounted.container.querySelector(primarySurface),
      });
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
}

test("native popup input hits the visible row and pages without focusing a button", async () => {
  await withApp({ uiConfig: { candidates_per_page: 2 } }, async ({ dom, primary }) => {
    await emit(dom, "candidate-snapshot", snapshotPayload());
    const pointer = (kind) => emit(dom, "candidate-pointer", { kind, x: 90, y: 48 });
    Object.defineProperty(dom.window, "devicePixelRatio", { value: 1.5 });
    let target = primary().querySelector('[aria-label="下一页"] polyline');
    dom.document.elementFromPoint = (x, y) => {
      assert.deepEqual([x, y], [60, 32]);
      return target;
    };
    const focused = dom.document.activeElement;
    await pointer("down");
    await pointer("leave");
    await pointer("up");
    assert.equal(primary().querySelector(".page-indicator").textContent, "1 / 2");
    await pointer("down");
    await pointer("up");
    assert.equal(primary().querySelector(".page-indicator").textContent, "2 / 2");
    target = primary().querySelector(".candidate-row .text");
    await pointer("move");
    assert.ok(target.closest("[data-hovered]"));
    await pointer("down");
    await pointer("up");
    await pointer("leave");
    assert.equal(target.closest("[data-hovered]"), null);
    assert.equal(dom.document.activeElement, focused);
    const selections = dom.bridge.invokeCalls.filter(({ cmd }) => cmd === "candidate_select");
    assert.deepEqual(selections.map(({ args }) => args), [{ candidateId: 13, snapshotRevision: 1 }]);
  });
});

test("paging away while hovering clears dwell state even if pointer leaves after row unmount", async () => {
  await withApp({ uiConfig: { candidates_per_page: 2 } }, async ({ dom, primary, dwellMs }) => {
    await emit(dom, "candidate-snapshot", snapshotPayload());
    const pointer = (kind) => emit(dom, "candidate-pointer", { kind, x: 20, y: 12 });
    let target = primary().querySelector('.candidate-row[data-candidate-id="11"]');
    dom.document.elementFromPoint = () => target;
    await pointer("move");
    assert.ok(target.hasAttribute("data-hovered"));
    // Keyboard pagination unmounts row 11 before the pointer leaves the popup.
    await emit(dom, "candidate-intent", { navigation_id: 1, nav: { page: { delta: 1 } } });
    assert.equal(primary().querySelector('[data-candidate-id="11"]'), null);
    target = null;
    await pointer("leave");
    // Returning to page 1 with the pointer outside must not open the stale menu.
    await emit(dom, "candidate-intent", { navigation_id: 2, nav: { page: { delta: -1 } } });
    await act(async () => new Promise((resolve) => setTimeout(resolve, dwellMs + 80)));
    await flushUi(2);
    assert.equal(dom.bridge.invokeCalls.some(({ cmd }) => cmd === "candidate_menu_open"), false);
  });
});

test("CandidateApp measures pages, navigates, appends tail, and commits only when selectable", async () => {
  await withApp({ uiConfig: { candidates_per_page: 2 } }, async ({ dom, mounted, primary }) => {
    await emit(dom, "candidate-snapshot", snapshotPayload());
    const visibleTexts = () =>
      Array.from(primary().querySelectorAll(".candidate-row .text"), (element) => element.textContent);
    const selectedText = () => primary().querySelector(".candidate-row.selected .text")?.textContent;
    const viewports = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_viewport");
    assert.deepEqual(visibleTexts(), ["一", "二"]);
    assert.equal(primary().querySelector(".page-indicator")?.textContent, "1 / 2");
    assert.equal(selectedText(), "一");
    assert.deepEqual(viewports().at(-1)?.args.viewport, {
      page_starts: [0, 2],
      page_index: 0,
      selected_index: 0,
      generation: 1,
      navigation_id: 0,
    });

    await emit(dom, "candidate-intent", { navigation_id: 1, nav: { move: { delta: 1 } } });
    assert.equal(selectedText(), "二");
    await emit(dom, "candidate-intent", { navigation_id: 2, nav: { page: { delta: 1 } } });
    assert.deepEqual(visibleTexts(), ["三"]);
    assert.equal(primary().querySelector(".page-indicator")?.textContent, "2 / 2");

    await emit(dom, "candidate-append", {
      native_revision: 2,
      candidates: [
        { id: 14, text: "四", annotation: null },
        { id: 15, text: "五", annotation: null },
      ],
    });
    assert.deepEqual(visibleTexts(), ["三", "四"]);
    assert.equal(selectedText(), "三");

    const selects = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_select");
    await mouse(primary().querySelector(".candidate-row"), "mousedown", { button: 0 });
    assert.deepEqual(selects().map((call) => call.args), [{ candidateId: 13, snapshotRevision: 1 }]);

    await emit(dom, "candidate-state", {
      native_revision: 3,
      state: { visible: true, selectable: false, anchor: snapshotPayload().anchor },
    });
    await mouse(primary().querySelector(".candidate-row"), "mousedown", { button: 0 });
    assert.equal(selects().length, 1);

    await emit(dom, "candidate-state", {
      native_revision: 4,
      hide_generation: 9,
      state: { visible: false, selectable: false, anchor: snapshotPayload().anchor },
    });
    await act(async () => new Promise((resolve) => setTimeout(resolve, 100)));
    await flushUi(2);
    assert.ok(dom.bridge.invokeCalls.some((call) => call.cmd === "candidate_finish_exit"));
    assert.equal(mounted.container.querySelector(primarySurface), null);

    // A batched hide plus identical snapshot still syncs the native content size.
    const sizeCalls = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_content_size").length;
    let sizeBefore = sizeCalls();
    await act(async () => {
      dom.bridge.emit("candidate-state", {
        native_revision: 5,
        hide_generation: 10,
        state: { visible: false, selectable: false, anchor: snapshotPayload().anchor },
      });
      dom.bridge.emit("candidate-snapshot", snapshotPayload({ native_revision: 6, generation: 2 }));
    });
    await flushUi(4);
    assert.equal(sizeCalls(), sizeBefore + 1);

    // Navigating while a shorter snapshot is pending layout must not throw.
    await act(async () => {
      dom.bridge.emit("candidate-snapshot", snapshotPayload({
        native_revision: 7,
        generation: 3,
        selected_id: 21,
        candidates: [{ id: 21, text: "甲", annotation: null }],
      }));
      primary().querySelector('button[aria-label="下一页"]')?.click();
    });
    await flushUi(4);
    assert.deepEqual(visibleTexts(), ["甲"]);
    assert.equal(primary().querySelector(".page-indicator")?.textContent, "1 / 1");

    // A hidden empty snapshot closes the surface; a later visible snapshot reopens it.
    sizeBefore = sizeCalls();
    await emit(dom, "candidate-snapshot", snapshotPayload({
      native_revision: 8,
      snapshot_revision: 8,
      generation: 0,
      selected_id: null,
      visible: false,
      selectable: false,
      hide_generation: 11,
      limits: null,
      candidates: [],
    }));
    await act(async () => new Promise((resolve) => setTimeout(resolve, 100)));
    await flushUi(2);
    assert.ok(dom.bridge.invokeCalls.some((call) =>
      call.cmd === "candidate_finish_exit" && call.args.generation === 11));
    assert.equal(primary(), null);

    await emit(dom, "candidate-snapshot", snapshotPayload({
      native_revision: 9,
      snapshot_revision: 9,
      generation: 4,
      selected_id: 31,
      candidates: [{ id: 31, text: "乙", annotation: null }],
    }));
    assert.deepEqual(visibleTexts(), ["乙"]);
    assert.equal(sizeCalls(), sizeBefore + 1);
  });
});

test("CandidateApp gates pointer commits and opens the action menu only after a valid dwell", async () => {
  const candidates = [
    { id: 11, text: "一", annotation: null, actionable: true, tags: ["user"] },
    { id: 12, text: "二", annotation: null, actionable: true, tags: ["correction"] },
    { id: 13, text: "三", annotation: null, actionable: false },
  ];
  await withApp({}, async ({ dom, primary, dwellMs }) => {
    await emit(dom, "candidate-snapshot", snapshotPayload({ candidates }));
    const rowFor = (id) => primary().querySelector(`.candidate-row[data-candidate-id="${id}"]`);
    const selects = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_select");

    const rightDown = await mouse(rowFor(11), "mousedown", { button: 2 });
    await mouse(rowFor(11), "mouseup", { button: 2 });
    const contextMenu = new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true });
    await act(async () => rowFor(11).dispatchEvent(contextMenu));
    await flushUi(2);
    const middleDown = await mouse(rowFor(11), "mousedown", { button: 1 });
    await mouse(rowFor(11), "mouseup", { button: 1 });
    assert.equal(selects().length, 0);
    assert.equal(rightDown.defaultPrevented, true);
    assert.equal(middleDown.defaultPrevented, true);
    assert.equal(contextMenu.defaultPrevented, true);

    const leftDown = await mouse(rowFor(12), "mousedown", { button: 0 });
    await mouse(rowFor(12), "mouseup", { button: 0 });
    assert.deepEqual(selects().map((call) => call.args), [{ candidateId: 12, snapshotRevision: 1 }]);
    assert.equal(leftDown.defaultPrevented, true);

    const openings = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_menu_open");
    const dwell = () => new Promise((resolve) => setTimeout(resolve, dwellMs + 80));
    await mouse(rowFor(11), "mouseover");
    await dwell();
    await flushUi(2);
    assert.deepEqual(openings().map((call) => call.args), [
      {
        candidateId: 11,
        snapshotRevision: 1,
        anchorX: 45,
        anchorY: 16,
      },
    ]);

    await mouse(rowFor(11), "mouseout");
    await mouse(rowFor(12), "mouseover");
    await dwell();
    await flushUi(2);
    assert.equal(openings().length, 1, "correction candidates never open the menu");
    await mouse(rowFor(12), "mouseout");

    await mouse(rowFor(13), "mouseover");
    await dwell();
    await flushUi(2);
    assert.equal(openings().length, 2);
    assert.equal(openings()[1].args.candidateId, 13);
    assert.equal(openings()[1].args.snapshotRevision, 1);
    await mouse(rowFor(13), "mouseout");

    await mouse(rowFor(11), "mouseover");
    await mouse(rowFor(11), "mouseout");
    await dwell();
    await flushUi(2);
    assert.equal(openings().length, 2, "leaving before the dwell cancels the menu");

    await emit(dom, "candidate-state", {
      native_revision: 2,
      state: { visible: true, selectable: false, anchor: snapshotPayload().anchor },
    });
    await mouse(rowFor(11), "mouseover");
    await dwell();
    await flushUi(2);
    assert.equal(openings().length, 2, "unselectable retained pages never open the menu");
  });

  await withApp({ uiConfig: { candidate_menu_enabled: false } }, async ({ dom, primary, dwellMs }) => {
    await emit(dom, "candidate-snapshot", snapshotPayload());
    await mouse(primary().querySelector(".candidate-row"), "mouseover");
    await new Promise((resolve) => setTimeout(resolve, dwellMs + 80));
    await flushUi(2);
    assert.equal(dom.bridge.invokeCalls.some((call) => call.cmd === "candidate_menu_open"), false);
  });
});

test("CandidateApp starts in the saved layout and keeps the highlight across repagination", async () => {
  const savedPreferences = Promise.withResolvers();
  const vertical = { ...createDefaultCandidateUi(), layout: "vertical", candidates_per_page: 9 };
  const horizontal = { ...vertical, layout: "horizontal" };
  const defaultTags = { gram: true, user: true, onnx: true, correction: true };
  let delayedResize;
  await withApp({
    handler: async (cmd, args) => {
      if (cmd === "candidate_get_preferences") return savedPreferences.promise;
      if (cmd === "candidate_content_size") {
        return args.height === 91 && delayedResize ? delayedResize.promise : true;
      }
      return undefined;
    },
    rect: function mockRect() {
      if (this.classList.contains("candidate-row")) return { width: 90, height: 32 };
      const layout = this.firstElementChild?.dataset.layout;
      return { width: 320, height: layout === "vertical" ? 360 : 91 };
    },
  }, async ({ dom, mounted, primary }) => {
    const selected = () => Number(primary()?.querySelector(".candidate-row.selected")?.dataset.candidateId);
    const sizeCalls = () => dom.bridge.invokeCalls.filter(({ cmd }) => cmd === "candidate_content_size");
    const viewports = () => dom.bridge.invokeCalls.filter(({ cmd }) => cmd === "candidate_viewport");
    const changeLayout = async (config) => {
      await act(async () => dom.bridge.emit("candidate-preferences-changed", {
        candidate_ui: config,
        candidate_tags: defaultTags,
      }));
      await flushUi(4);
    };

    await emit(dom, "candidate-snapshot", snapshotPayload({
      limits: { ...snapshotPayload().limits, maxWindowWidth: 400 },
      selected_id: 18,
      candidates: Array.from({ length: 9 }, (_, index) => ({ id: 11 + index, text: String(index), annotation: null })),
    }));
    assert.equal(primary(), null);
    assert.equal(sizeCalls().length, 0);

    await act(async () => savedPreferences.resolve({ candidate_ui: vertical, candidate_tags: defaultTags }));
    await flushUi(4);
    assert.equal(primary()?.dataset.layout, "vertical");
    assert.equal(primary()?.style.minWidth, "160px");
    assert.equal(selected(), 18);
    assert.deepEqual(viewports().at(-1)?.args.viewport, {
      page_starts: [0, 8],
      page_index: 0,
      selected_index: 7,
      generation: 1,
      navigation_id: 0,
    });

    delayedResize = Promise.withResolvers();
    await changeLayout(horizontal);
    assert.equal(primary()?.dataset.layout, "vertical");
    assert.equal(sizeCalls().at(-1)?.args.height, 91);
    await changeLayout(vertical);
    assert.equal(sizeCalls().length, 2);
    await act(async () => delayedResize.resolve(true));
    await flushUi(4);
    assert.equal(sizeCalls().at(-1)?.args.height, 360);
    assert.equal(sizeCalls().length, 3);
    assert.equal(viewports().length, 1);

    delayedResize = null;
    await changeLayout(horizontal);
    assert.equal(primary()?.dataset.layout, "horizontal");
    assert.equal(primary()?.style.minWidth, "280px");
    assert.equal(selected(), 18);
    assert.deepEqual(viewports().at(-1)?.args.viewport, {
      page_starts: [0, 2, 4, 6, 8],
      page_index: 3,
      selected_index: 1,
      generation: 1,
      navigation_id: 0,
    });
  });
});

test("CandidateApp updates tag annotations and system color mode while the window stays open", async () => {
  const appearance = { ...createDefaultCandidateUi(), candidates_per_page: 3, enter_ms: 0, exit_ms: 10 };
  const initialPreferences = Promise.withResolvers();
  let tags;
  let media;
  await withApp({
    uiConfig: appearance,
    handler: async (cmd) => (cmd === "candidate_get_preferences" ? initialPreferences.promise : undefined),
    setup: (dom) => {
      media = Object.assign(new dom.window.EventTarget(), { matches: false });
      dom.window.matchMedia = () => media;
    },
  }, async ({ dom, primary }) => {
    await emit(dom, "candidate-preferences-changed", {
      candidate_ui: appearance,
      candidate_tags: { gram: false, user: true, onnx: false, correction: true },
    });
    await emit(dom, "candidate-snapshot", snapshotPayload({
      candidates: [
        { id: 11, text: "一", tags: ["correction", "gram", "onnx", "user"], annotation: "hint" },
        { id: 12, text: "二", tags: ["onnx"], annotation: null },
      ],
    }));
    const annotations = () =>
      Array.from(primary().querySelectorAll(".candidate-row"), (row) => row.querySelector(".annotation")?.textContent ?? null);
    assert.deepEqual(annotations(), ["纠错 · user · hint", null]);

    tags = { gram: false, user: true, onnx: false, correction: false };
    await emit(dom, "candidate-preferences-changed", {
      candidate_ui: appearance,
      candidate_tags: tags,
    });
    assert.deepEqual(annotations(), ["user · hint", null]);

    await act(async () => initialPreferences.resolve({
      candidate_ui: appearance,
      candidate_tags: { gram: true, user: true, onnx: true, correction: true },
    }));
    await flushUi(4);
    assert.deepEqual(annotations(), ["user · hint", null], "late initial tags cannot override live updates");

    const color = () => primary().closest(".candidate-frame").style.getPropertyValue("--candidate-bg");
    assert.equal(color(), appearance.colors.background);
    await act(async () => {
      media.matches = true;
      media.dispatchEvent(new dom.window.Event("change"));
    });
    assert.equal(color(), appearance.dark_colors.background);
    await act(async () => {
      media.matches = false;
      media.dispatchEvent(new dom.window.Event("change"));
    });
    assert.equal(color(), appearance.colors.background);
  });
});

test("CandidateApp syncs native hand cursor for clickable rows and resets on disable or leave", async () => {
  await withApp({}, async ({ dom, primary }) => {
    await emit(dom, "candidate-snapshot", snapshotPayload());
    const cursors = () => dom.bridge.invokeCalls
      .filter((call) => call.cmd === "candidate_popup_cursor")
      .map((call) => call.args.pointer);

    let hit = () => primary().querySelector('[data-candidate-id="11"]');
    dom.document.elementFromPoint = () => hit();

    await emit(dom, "candidate-pointer", { kind: "move", x: 20, y: 12 });
    await emit(dom, "candidate-pointer", { kind: "move", x: 24, y: 12 });
    assert.deepEqual(cursors(), [true]);

    await emit(dom, "candidate-state", {
      state: { immediate: true, visible: true, selectable: false, anchor: { left: 100, top: 200, right: 120, bottom: 224 } },
      native_revision: 2,
    });
    assert.deepEqual(cursors(), [true, false]);

    await emit(dom, "candidate-state", {
      state: { immediate: true, visible: true, selectable: true, anchor: { left: 100, top: 200, right: 120, bottom: 224 } },
      native_revision: 3,
    });
    assert.deepEqual(cursors(), [true, false, true]);

    hit = () => primary().querySelector(".page-indicator");
    await emit(dom, "candidate-pointer", { kind: "move", x: 240, y: 12 });
    assert.deepEqual(cursors(), [true, false, true, false]);

    hit = () => primary().querySelector('[data-candidate-id="12"]');
    await emit(dom, "candidate-pointer", { kind: "move", x: 100, y: 12 });
    await emit(dom, "candidate-pointer", { kind: "leave", x: 0, y: 0 });
    assert.deepEqual(cursors(), [true, false, true, false, true, false]);
  });
});
