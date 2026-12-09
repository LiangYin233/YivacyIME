import assert from "node:assert/strict";
import test from "node:test";
import { act } from "react";
import {
  clickElement,
  createSampleSettings,
  flushUi,
  installUiDom,
  loadUiModules,
  mountReact,
} from "../test-support.mjs";

test("CandidateOverridePanel lists overrides, clears one row, and gates clearing them all", async () => {
  let entries = [
    { code: "nihao", text: "你好", kind: "blocked", weight: 0 },
    { code: "beijing", text: "北京", kind: "pinned", weight: 0 },
  ];
  const pageQueries = [];
  let pendingClearAll = null;
  let clearAllCalls = 0;
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_get_candidate_override_page") {
        pageQueries.push(args);
        return {
          total_count: entries.length,
          entries: entries.slice(args.offset, args.offset + args.pageSize),
        };
      }
      if (cmd === "settings_clear_candidate_override") {
        entries = entries.filter((entry) => !(entry.code === args.code && entry.text === args.text));
        return true;
      }
      if (cmd === "settings_clear_all_candidate_overrides") {
        clearAllCalls += 1;
        return new Promise((resolve) => {
          pendingClearAll = resolve;
        });
      }
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const {
      store: { SettingsProvider },
      panel: { CandidateOverridePanel },
    } = await loadUiModules({
      store: "src/settings/store.tsx",
      panel: "src/settings/sections/CandidateOverridePanel.tsx",
    });

    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(CandidateOverridePanel)),
    );
    try {
      await flushUi(4);

      assert.deepEqual(pageQueries.at(-1), { offset: 0, pageSize: 8 });
      const rows = () => Array.from(mounted.container.querySelectorAll(".user-table-wrap tbody tr"));
      assert.deepEqual(
        rows().map((row) => row.querySelector("td")?.textContent),
        ["屏蔽", "置顶"],
      );
      assert.match(mounted.container.textContent, /2 条/);

      await clickElement(mounted.container.querySelector('button[aria-label="解除 你好 的屏蔽"]'));
      await flushUi(4);
      assert.equal(entries.length, 1);
      assert.deepEqual(
        rows().map((row) => row.querySelector("td")?.textContent),
        ["置顶"],
      );

      const clearButton = mounted.container.querySelector("#overrides-clear");
      const dialog = () => mounted.container.querySelector("dialog.confirm-dialog");
      const focusIs = (element) => dom.document.activeElement === element;
      // happy-dom does not focus a button on click, so mirror the browser by
      // focusing the trigger before it opens; the dialog restores that element.
      const openDialog = async () => {
        await act(async () => {
          clearButton.focus();
          clearButton.click();
        });
        await flushUi(2);
      };
      const dispatchCancel = async () => {
        await act(async () => {
          dialog().dispatchEvent(new dom.window.Event("cancel", { cancelable: true }));
        });
        await flushUi(2);
      };

      await openDialog();
      assert.equal(dialog().tagName, "DIALOG");
      assert.equal(dialog().open, true);
      // Modality comes from showModal(): the dialog sits in the top layer, so the
      // page behind it is inert instead of merely covered by a role="dialog" div.
      assert.ok(dom.modalDialogs.includes(dialog()));
      assert.ok(!mounted.container.querySelector('[aria-modal="true"]'), "no aria-modal stand-in");
      assert.ok(focusIs(dialog().querySelector(".confirm-cancel")), "the dialog opens with focus on cancel");
      assert.equal(clearAllCalls, 0);

      // Escape and the cancel button both close without clearing, and focus
      // returns to the button that opened the dialog.
      await dispatchCancel();
      assert.ok(!dialog(), "the dialog closes");
      assert.ok(focusIs(clearButton), "Escape returns focus to the trigger");
      assert.equal(clearAllCalls, 0);

      await openDialog();
      await clickElement(dialog().querySelector(".confirm-cancel"));
      assert.ok(!dialog(), "the dialog closes");
      assert.ok(focusIs(clearButton), "cancel returns focus to the trigger");
      assert.equal(clearAllCalls, 0);

      await openDialog();
      await act(async () => {
        dialog().click();
      });
      await flushUi(2);
      assert.ok(!dialog(), "the dialog closes");
      assert.equal(clearAllCalls, 0);

      // A double click submits once; the busy dialog refuses Escape and cancel.
      await openDialog();
      const confirmButton = dialog().querySelector(".confirm-confirm");
      await act(async () => {
        confirmButton.click();
        confirmButton.click();
      });
      await flushUi(2);
      assert.equal(clearAllCalls, 1);
      assert.equal(confirmButton.textContent, "正在清空…");
      assert.equal(dialog().querySelector(".confirm-cancel").disabled, true);
      await dispatchCancel();
      assert.ok(dialog());
      await clickElement(dialog().querySelector(".confirm-cancel"));
      assert.ok(dialog());

      // A failed clear keeps the dialog open with fresh buttons so it can retry.
      const finishClearAll = async (cleared) => {
        if (cleared) entries = [];
        const resolve = pendingClearAll;
        pendingClearAll = null;
        await act(async () => {
          resolve(cleared);
        });
        await flushUi(4);
      };
      await finishClearAll(false);
      assert.equal(clearAllCalls, 1);
      assert.equal(dialog().tagName, "DIALOG");
      assert.equal(entries.length, 1);
      const retryButton = dialog().querySelector(".confirm-confirm");
      assert.equal(retryButton.disabled, false);
      assert.equal(retryButton.textContent, "确认清空");

      await act(async () => {
        retryButton.click();
      });
      await flushUi(2);
      assert.equal(clearAllCalls, 2);
      await finishClearAll(true);
      assert.equal(clearAllCalls, 2);
      assert.ok(!dialog(), "the dialog closes");
      assert.equal(entries.length, 0);
      assert.match(mounted.container.textContent, /暂无候选干预/);
      assert.ok(mounted.container.querySelector("#overrides-clear").disabled);

      // Turning the menu off only stops it from opening; the panel keeps working.
      const toggle = mounted.container.querySelector("#candidate-menu-enabled");
      assert.equal(toggle.checked, true);
      await clickElement(toggle);
      await flushUi(4);
      const update = dom.bridge.invokeCalls.filter(({ cmd }) => cmd === "settings_update").at(-1);
      assert.equal(update.args.change.type, "candidate_ui");
      assert.equal(update.args.change.config.candidate_menu_enabled, false);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
