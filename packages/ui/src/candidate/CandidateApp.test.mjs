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

test("CandidateApp measures pages, navigates via intents, appends tail, and gates selection", async () => {
  const initialTags = Promise.withResolvers();
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") {
        return { ...createDefaultCandidateUi(), candidates_per_page: 2, enter_ms: 0, exit_ms: 10 };
      }
      if (cmd === "candidate_get_tags") return initialTags.promise;
      if (cmd === "candidate_content_size") return true;
      if (cmd === "candidate_timing_enabled") return false;
      if (cmd === "get_candidate_snapshot") return null;
      return undefined;
    },
  });

  try {
    dom.window.Element.prototype.getBoundingClientRect = function mockRect() {
      if (this.classList?.contains("candidate-row")) {
        return { width: 90, height: 32, top: 0, left: 0, right: 90, bottom: 32 };
      }
      return { width: 280, height: 42, top: 0, left: 0, right: 280, bottom: 42 };
    };

    const React = await import("react");
    const { CandidateApp } = await loadUiModule("src/candidate/CandidateApp.tsx");
    const mounted = await mountReact(React.createElement(CandidateApp));

    try {
      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload());
      });
      await flushUi(4);

      const primarySurface = ".candidate-frame:not(.candidate-stage) > .candidate-surface";
      const visibleTexts = () =>
        Array.from(mounted.container.querySelectorAll(`${primarySurface} .candidate-row .text`))
          .map((el) => el.textContent);
      assert.deepEqual(visibleTexts(), ["一", "二"]);
      assert.equal(mounted.container.querySelector(`${primarySurface} .page-indicator`)?.textContent, "1 / 2");
      assert.equal(
        mounted.container.querySelector(`${primarySurface} .candidate-row.selected .text`)?.textContent,
        "一",
      );

      const viewportCalls = () => dom.bridge.invokeCalls.filter((c) => c.cmd === "candidate_viewport");
      const viewport = viewportCalls().at(-1)?.args.viewport;
      assert.deepEqual(viewport.page_starts, [0, 2]);
      assert.equal(viewport.page_index, 0);
      assert.equal(viewport.selected_index, 0);

      // Move right onto candidate 12, then turn to page 2 (candidate 13).
      await act(async () => {
        dom.bridge.emit("candidate-intent", { navigation_id: 1, nav: { move: { delta: 1 } } });
      });
      await flushUi(2);
      assert.equal(
        mounted.container.querySelector(`${primarySurface} .candidate-row.selected .text`)?.textContent,
        "二",
      );

      await act(async () => {
        dom.bridge.emit("candidate-intent", { navigation_id: 2, nav: { page: { delta: 1 } } });
      });
      await flushUi(2);
      assert.deepEqual(visibleTexts(), ["三"]);
      assert.equal(mounted.container.querySelector(`${primarySurface} .page-indicator`)?.textContent, "2 / 2");

      // Appending tail candidates extends pages without resetting page 2 highlight.
      await act(async () => {
        dom.bridge.emit("candidate-append", {
          native_revision: 2,
          candidates: [
            { id: 14, text: "四", annotation: null },
            { id: 15, text: "五", annotation: null },
          ],
        });
      });
      await flushUi(4);
      assert.deepEqual(visibleTexts(), ["三", "四"]);
      assert.equal(
        mounted.container.querySelector(`${primarySurface} .candidate-row.selected .text`)?.textContent,
        "三",
      );

      // Candidate rows commit via `mousedown` (with preventDefault) so focus stays in the editor.
      const pressCandidateRow = async (row) => {
        await act(async () => {
          row.dispatchEvent(new dom.window.MouseEvent("mousedown", { bubbles: true, cancelable: true }));
        });
        await flushUi(2);
      };
      const firstRow = mounted.container.querySelector(`${primarySurface} .candidate-row`);
      await pressCandidateRow(firstRow);
      const selects = () => dom.bridge.invokeCalls.filter((c) => c.cmd === "candidate_select");
      assert.equal(selects().length, 1);
      assert.deepEqual(selects()[0].args, {
        candidateId: 13,
        snapshotRevision: 1,
      });

      // Unselectable retained candidates must ignore row mousedown.
      await act(async () => {
        dom.bridge.emit("candidate-state", {
          native_revision: 3,
          state: { visible: true, selectable: false, anchor: snapshotPayload().anchor },
        });
      });
      await flushUi(2);
      await pressCandidateRow(mounted.container.querySelector(`${primarySurface} .candidate-row`));
      assert.equal(selects().length, 1);

      // Native hide state triggers exit acknowledgment after the exit duration.
      await act(async () => {
        dom.bridge.emit("candidate-state", {
          native_revision: 4,
          hide_generation: 9,
          state: { visible: false, selectable: false, anchor: snapshotPayload().anchor },
        });
      });
      await act(async () => {
        await new Promise((resolvePromise) => setTimeout(resolvePromise, 100));
      });
      await flushUi(2);
      assert.equal(
        dom.bridge.invokeCalls.some((c) => c.cmd === "candidate_finish_exit"),
        true,
      );

      // Batched hide + identical snapshot must still trigger native content-size sync.
      const sizeCallsBeforeBatch = dom.bridge.invokeCalls.filter((c) => c.cmd === "candidate_content_size").length;
      await act(async () => {
        dom.bridge.emit("candidate-state", {
          native_revision: 5,
          hide_generation: 10,
          state: { visible: false, selectable: false, anchor: snapshotPayload().anchor },
        });
        dom.bridge.emit("candidate-snapshot", snapshotPayload({ native_revision: 6, generation: 2 }));
      });
      await flushUi(4);
      const sizeCallsAfterBatch = dom.bridge.invokeCalls.filter((c) => c.cmd === "candidate_content_size").length;
      assert.equal(sizeCallsAfterBatch, sizeCallsBeforeBatch + 1);

      // Clicking page navigation while a shorter snapshot is pending layout must not throw.
      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload({
          native_revision: 7,
          generation: 3,
          selected_id: 21,
          candidates: [{ id: 21, text: "甲", annotation: null }],
        }));
        const nextBtn = mounted.container.querySelector(`${primarySurface} button[aria-label="下一页"]`);
        nextBtn?.click();
      });
      await flushUi(4);
      assert.deepEqual(visibleTexts(), ["甲"]);
      assert.equal(mounted.container.querySelector(`${primarySurface} .page-indicator`)?.textContent, "1 / 1");

      // A hidden empty snapshot closes the surface cleanly and later visible snapshots still render.
      const sizeCallsBeforeHidden = dom.bridge.invokeCalls.filter((c) => c.cmd === "candidate_content_size").length;
      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload({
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
      });
      await act(async () => {
        await new Promise((resolvePromise) => setTimeout(resolvePromise, 100));
      });
      await flushUi(2);
      assert.equal(
        dom.bridge.invokeCalls.some((c) => c.cmd === "candidate_finish_exit" && c.args.generation === 11),
        true,
      );
      assert.equal(mounted.container.querySelector(primarySurface), null);

      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload({
          native_revision: 9,
          snapshot_revision: 9,
          generation: 4,
          selected_id: 31,
          candidates: [{ id: 31, text: "乙", annotation: null }],
        }));
      });
      await flushUi(4);
      assert.deepEqual(visibleTexts(), ["乙"]);
      const sizeCallsAfterReopen = dom.bridge.invokeCalls.filter((c) => c.cmd === "candidate_content_size").length;
      assert.equal(sizeCallsAfterReopen, sizeCallsBeforeHidden + 1);

      // UI-layer tag filtering hides disabled provenance/model tags immediately without hiding extensions.
      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload({
          native_revision: 10,
          snapshot_revision: 10,
          generation: 5,
          selected_id: 41,
          candidates: [
            { id: 41, text: "丁", tags: ["correction", "gram", "onnx", "user"], annotation: "hint" },
            { id: 42, text: "戊", tags: ["onnx"], annotation: null },
          ],
        }));
      });
      await flushUi(4);
      const visibleAnnotations = () =>
        Array.from(mounted.container.querySelectorAll(`${primarySurface} .candidate-row`))
          .map((row) => row.querySelector(".annotation")?.textContent ?? null);
      assert.deepEqual(visibleAnnotations(), ["纠错 · gram · onnx · user · hint", "onnx"]);

      assert.ok(dom.bridge.invokeCalls.some((call) => call.cmd === "candidate_get_tags"));
      await act(async () => {
        dom.bridge.emit("candidate-tags-changed", {
          gram: false,
          user: true,
          onnx: false,
          correction: false,
        });
      });
      await flushUi(4);
      assert.deepEqual(visibleAnnotations(), ["user · hint", null]);

      await act(async () => {
        initialTags.resolve({ gram: true, user: true, onnx: true, correction: true });
      });
      await flushUi(4);
      assert.deepEqual(visibleAnnotations(), ["user · hint", null], "live tags take precedence over the initial read");
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateApp commits the candidate only on a primary-button press", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") {
        return { ...createDefaultCandidateUi(), candidates_per_page: 3, enter_ms: 0, exit_ms: 10 };
      }
      if (cmd === "candidate_get_tags") return { gram: true, user: true, onnx: true, correction: true };
      if (cmd === "candidate_content_size") return true;
      if (cmd === "candidate_timing_enabled") return false;
      if (cmd === "get_candidate_snapshot") return null;
      return undefined;
    },
  });

  try {
    dom.window.Element.prototype.getBoundingClientRect = function mockRect() {
      if (this.classList?.contains("candidate-row")) {
        return { width: 90, height: 32, top: 0, left: 0, right: 90, bottom: 32 };
      }
      return { width: 280, height: 42, top: 0, left: 0, right: 280, bottom: 42 };
    };

    const React = await import("react");
    const { CandidateApp } = await loadUiModule("src/candidate/CandidateApp.tsx");
    const mounted = await mountReact(React.createElement(CandidateApp));

    try {
      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload());
      });
      await flushUi(4);

      const primarySurface = ".candidate-frame:not(.candidate-stage) > .candidate-surface";
      const row = mounted.container.querySelector(`${primarySurface} .candidate-row[data-candidate-id="12"]`);
      const press = async (type, init) => {
        const event = new dom.window.MouseEvent(type, { bubbles: true, cancelable: true, ...init });
        await act(async () => {
          row.dispatchEvent(event);
        });
        await flushUi(2);
        return event;
      };
      const selects = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_select");

      // A right press, its release, and the context-menu event never commit.
      const rightDown = await press("mousedown", { button: 2 });
      await press("mouseup", { button: 2 });
      await press("contextmenu", { button: 2 });
      // A middle press and its release never commit either.
      const middleDown = await press("mousedown", { button: 1 });
      await press("mouseup", { button: 1 });
      assert.deepEqual(selects(), []);
      assert.equal(rightDown.defaultPrevented, true, "the press still keeps the editor focus");
      assert.equal(middleDown.defaultPrevented, true);

      // The primary press commits the candidate under the pointer.
      const leftDown = await press("mousedown", { button: 0 });
      await press("mouseup", { button: 0 });
      assert.deepEqual(selects().map((call) => call.args), [
        { candidateId: 12, snapshotRevision: 1 },
      ]);
      assert.equal(leftDown.defaultPrevented, true);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateApp opens the candidate menu after resting the pointer and reports actionability", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") {
        return { ...createDefaultCandidateUi(), candidates_per_page: 3, enter_ms: 0, exit_ms: 10 };
      }
      if (cmd === "candidate_get_tags") return { gram: true, user: true, onnx: true, correction: true };
      if (cmd === "candidate_content_size") return true;
      if (cmd === "candidate_timing_enabled") return false;
      if (cmd === "get_candidate_snapshot") return null;
      return undefined;
    },
  });

  try {
    dom.window.Element.prototype.getBoundingClientRect = function mockRect() {
      if (this.classList?.contains("candidate-row")) {
        return { width: 90, height: 32, top: 0, left: 0, right: 90, bottom: 32 };
      }
      return { width: 280, height: 42, top: 0, left: 0, right: 280, bottom: 42 };
    };

    const React = await import("react");
    const { CandidateApp, CANDIDATE_MENU_DWELL_MS } = await loadUiModule("src/candidate/CandidateApp.tsx");
    const mounted = await mountReact(React.createElement(CandidateApp));

    try {
      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload({
          candidates: [
            { id: 11, text: "一", annotation: null, actionable: true, tags: ["user"] },
            { id: 12, text: "😊", annotation: null, actionable: false },
            { id: 13, text: "衣", annotation: null, actionable: true, tags: ["correction"] },
          ],
        }));
      });
      await flushUi(4);

      const primarySurface = ".candidate-frame:not(.candidate-stage) > .candidate-surface";
      const rowFor = (id) => mounted.container.querySelector(`${primarySurface} .candidate-row[data-candidate-id="${id}"]`);
      const hover = async (row) => {
        await act(async () => {
          row.dispatchEvent(new dom.window.MouseEvent("mouseover", { bubbles: true, cancelable: true }));
        });
        await flushUi(2);
      };
      const leave = async (row) => {
        await act(async () => {
          row.dispatchEvent(new dom.window.MouseEvent("mouseout", { bubbles: true, cancelable: true }));
        });
        await flushUi(2);
      };
      const dwell = () => new Promise((resolve) => setTimeout(resolve, CANDIDATE_MENU_DWELL_MS + 100));
      const opens = () => dom.bridge.invokeCalls.filter((call) => call.cmd === "candidate_menu_open");

      // WebView2's own context menu must never replace the candidate menu.
      const contextMenu = new dom.window.MouseEvent("contextmenu", { bubbles: true, cancelable: true });
      await act(async () => {
        rowFor(11).dispatchEvent(contextMenu);
      });
      await flushUi(2);
      assert.equal(contextMenu.defaultPrevented, true);
      assert.equal(opens().length, 0);

      await hover(rowFor(11));
      await dwell();
      assert.equal(opens().length, 1);
      assert.deepEqual(opens()[0].args.target, {
        candidate_id: 11,
        text: "一",
        snapshot_revision: 1,
        actionable: true,
        user_entry: true,
        pinned: false,
        anchor_x: 45,
        anchor_y: 16,
      });

      await leave(rowFor(11));
      await hover(rowFor(12));
      await dwell();
      assert.equal(opens().length, 2);
      assert.equal(opens()[1].args.target.actionable, false);
      assert.equal(opens()[1].args.target.user_entry, false);

      // A correction candidate must stay untouched.
      await leave(rowFor(12));
      await hover(rowFor(13));
      await dwell();
      assert.equal(opens().length, 2);

      // Leaving before the dwell elapses keeps the menu closed.
      await leave(rowFor(12));
      await hover(rowFor(11));
      await leave(rowFor(11));
      await dwell();
      assert.equal(opens().length, 2);

      // A retained but unselectable page keeps the menu closed.
      await act(async () => {
        dom.bridge.emit("candidate-state", {
          native_revision: 2,
          state: { visible: true, selectable: false, anchor: snapshotPayload().anchor },
        });
      });
      await flushUi(2);
      await hover(rowFor(11));
      await dwell();
      assert.equal(opens().length, 2);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateApp keeps the menu closed while the setting disables it", async () => {
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") {
        return {
          ...createDefaultCandidateUi(),
          candidates_per_page: 3,
          enter_ms: 0,
          exit_ms: 10,
          candidate_menu_enabled: false,
        };
      }
      if (cmd === "candidate_get_tags") return { gram: true, user: true, onnx: true, correction: true };
      if (cmd === "candidate_content_size") return true;
      if (cmd === "candidate_timing_enabled") return false;
      if (cmd === "get_candidate_snapshot") return null;
      return undefined;
    },
  });

  try {
    dom.window.Element.prototype.getBoundingClientRect = function mockRect() {
      if (this.classList?.contains("candidate-row")) {
        return { width: 90, height: 32, top: 0, left: 0, right: 90, bottom: 32 };
      }
      return { width: 280, height: 42, top: 0, left: 0, right: 280, bottom: 42 };
    };

    const React = await import("react");
    const { CandidateApp, CANDIDATE_MENU_DWELL_MS } = await loadUiModule("src/candidate/CandidateApp.tsx");
    const mounted = await mountReact(React.createElement(CandidateApp));

    try {
      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload());
      });
      await flushUi(4);

      const row = mounted.container.querySelector(
        ".candidate-frame:not(.candidate-stage) > .candidate-surface .candidate-row[data-candidate-id=\"11\"]",
      );
      await act(async () => {
        row.dispatchEvent(new dom.window.MouseEvent("mouseover", { bubbles: true, cancelable: true }));
      });
      await flushUi(2);
      await new Promise((resolve) => setTimeout(resolve, CANDIDATE_MENU_DWELL_MS + 100));

      assert.equal(
        dom.bridge.invokeCalls.some((call) => call.cmd === "candidate_menu_open"),
        false,
      );
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateApp starts in the saved layout and keeps the highlight across repagination", async () => {
  const savedAppearance = Promise.withResolvers();
  const vertical = { ...createDefaultCandidateUi(), layout: "vertical", candidates_per_page: 9 };
  const horizontal = { ...vertical, layout: "horizontal" };
  let delayedResize;
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd, args) => {
      if (cmd === "candidate_get_ui_config") return savedAppearance.promise;
      if (cmd === "candidate_content_size") return args.height === 91 && delayedResize ? delayedResize.promise : true;
      return undefined;
    },
  });

  try {
    dom.window.Element.prototype.getBoundingClientRect = function mockRect() {
      if (this.classList.contains("candidate-row")) return { width: 90, height: 32 };
      const layout = this.firstElementChild?.dataset.layout;
      return { width: 320, height: layout === "vertical" ? 360 : 91 };
    };

    const React = await import("react");
    const { CandidateApp } = await loadUiModule("src/candidate/CandidateApp.tsx");
    const mounted = await mountReact(React.createElement(CandidateApp));
    try {
      const primary = () => mounted.container.querySelector(".candidate-frame:not(.candidate-stage) > .candidate-surface");
      const selected = () => Number(primary()?.querySelector(".candidate-row.selected")?.dataset.candidateId);
      const sizeCalls = () => dom.bridge.invokeCalls.filter(({ cmd }) => cmd === "candidate_content_size");
      const viewports = () => dom.bridge.invokeCalls.filter(({ cmd }) => cmd === "candidate_viewport");
      const changeLayout = async (config) => {
        await act(async () => dom.bridge.emit("candidate-ui-changed", config));
        await flushUi(4);
      };

      await act(async () => {
        dom.bridge.emit("candidate-snapshot", snapshotPayload({
          limits: { ...snapshotPayload().limits, maxWindowWidth: 400 },
          selected_id: 18,
          candidates: Array.from({ length: 9 }, (_, index) => ({ id: 11 + index, text: String(index), annotation: null })),
        }));
      });
      await flushUi(4);
      assert.equal(primary(), null);
      assert.equal(sizeCalls().length, 0);

      await act(async () => savedAppearance.resolve(vertical));
      await flushUi(4);
      assert.equal(primary()?.dataset.layout, "vertical");
      assert.equal(primary()?.style.minWidth, "160px");
      assert.equal(selected(), 18);
      assert.deepEqual(viewports().at(-1)?.args.viewport, {
        page_starts: [0, 8], page_index: 0, selected_index: 7, generation: 1, navigation_id: 0,
      });

      delayedResize = Promise.withResolvers();
      await changeLayout(horizontal);
      assert.equal(primary()?.dataset.layout, "vertical");
      assert.equal(sizeCalls().at(-1)?.args.height, 91);
      await changeLayout(vertical);
      assert.equal(sizeCalls().length, 2, "the latest resize waits for the outstanding native call");
      await act(async () => delayedResize.resolve(true));
      await flushUi(4);
      assert.equal(sizeCalls().at(-1)?.args.height, 360);
      assert.equal(sizeCalls().length, 3);
      assert.equal(viewports().length, 1, "the superseded horizontal viewport is never published");

      delayedResize = null;
      await changeLayout(horizontal);
      assert.equal(primary()?.dataset.layout, "horizontal");
      assert.equal(primary()?.style.minWidth, "280px");
      assert.equal(selected(), 18);
      assert.deepEqual(viewports().at(-1)?.args.viewport, {
        page_starts: [0, 2, 4, 6, 8], page_index: 3, selected_index: 1, generation: 1, navigation_id: 0,
      });
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("CandidateApp follows system color mode while the candidate window stays open", async () => {
  const appearance = createDefaultCandidateUi();
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd) => {
      if (cmd === "candidate_get_ui_config") return appearance;
      if (cmd === "candidate_content_size") return true;
      return undefined;
    },
  });
  try {
    const media = Object.assign(new dom.window.EventTarget(), { matches: false });
    dom.window.matchMedia = () => media;
    dom.window.Element.prototype.getBoundingClientRect = function mockRect() {
      return { width: 280, height: 45 };
    };
    const React = await import("react");
    const { CandidateApp } = await loadUiModule("src/candidate/CandidateApp.tsx");
    const mounted = await mountReact(React.createElement(CandidateApp));
    try {
      await act(async () => dom.bridge.emit("candidate-snapshot", snapshotPayload()));
      await flushUi(4);
      const color = () => mounted.container.querySelector(".candidate-frame:not(.candidate-stage)").style.getPropertyValue("--candidate-bg");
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
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
