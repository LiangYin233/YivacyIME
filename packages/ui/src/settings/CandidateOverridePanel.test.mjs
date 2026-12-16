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
      page: { UserPage },
    } = await loadUiModules({
      store: "src/settings/store.tsx",
      page: "src/settings/sections/UserPage.tsx",
    });

    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(UserPage)),
    );
    try {
      const tab = mounted.container.querySelector("#user-tab-overrides");
      await clickElement(tab);
      assert.deepEqual(pageQueries, [{ offset: 0, pageSize: 8 }]);
      assert.equal(tab.querySelector(".user-tab-count").textContent, "2");
      const rows = () => Array.from(mounted.container.querySelectorAll("#user-panel-overrides tbody tr"));
      assert.deepEqual(
        rows().map((row) => row.querySelector("td")?.textContent),
        ["屏蔽", "置顶"],
      );
      assert.match(mounted.container.textContent, /2 条/);

      const refreshButton = mounted.container.querySelector("#candidate-overrides-refresh");
      const requestsBeforeRefresh = pageQueries.length;
      await clickElement(refreshButton);
      await flushUi(4);
      assert.equal(pageQueries.length, requestsBeforeRefresh + 1);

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
      assert.match(dialog().textContent, /永久词条、智能调频与上下文搭配不受影响/);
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
      assert.equal(tab.querySelector(".user-tab-count"), null);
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

test("UserPage loads only the active tab and preserves per-tab sort, search, page and badge", async () => {
  const permanentEntries = Array.from({ length: 10 }, (_, index) => ({
    code: `code${index + 1}`,
    text: `词条${index + 1}`,
    frequency: 10 - index,
  }));
  const pageQueries = [];
  let candidateQueries = 0;
  const stalePage = Promise.withResolvers();
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_get_user_context_bigram_page") return stalePage.promise;
      if (cmd === "settings_get_user_dictionary_page") {
        pageQueries.push(args);
        if (args.layer === "frequency") return { total_count: 0, entries: [] };
        const matches = permanentEntries.filter((entry) => `${entry.text} ${entry.code}`.includes(args.search));
        return {
          total_count: matches.length,
          entries: matches.slice(args.offset, args.offset + args.pageSize),
        };
      }
      if (cmd === "settings_get_candidate_override_page") {
        candidateQueries += 1;
        return {
          total_count: 2,
          entries: [
            { code: "nihao", text: "你好", kind: "blocked", weight: 0 },
            { code: "beijing", text: "北京", kind: "pinned", weight: 0 },
          ].slice(args.offset, args.offset + args.pageSize),
        };
      }
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const {
      store: { SettingsProvider },
      app: { SettingsApp },
    } = await loadUiModules({
      store: "src/settings/store.tsx",
      app: "src/settings/SettingsApp.tsx",
    });
    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(SettingsApp)),
    );
    try {
      await clickElement([...mounted.container.querySelectorAll(".nav-item")].find((item) => item.textContent.includes("用户词典")));
      const tabs = () => Array.from(mounted.container.querySelectorAll('[role="tab"]'));
      const permanentTab = tabs().find((tab) => tab.id === "user-tab-permanent");
      const frequencyTab = tabs().find((tab) => tab.id === "user-tab-frequency");
      const overridesTab = tabs().find((tab) => tab.id === "user-tab-overrides");
      assert.equal(tabs().length, 4);
      assert.equal(permanentTab.getAttribute("aria-label"), "永久词条，10 条");
      assert.equal(frequencyTab.querySelector(".user-tab-count"), null);
      assert.equal(overridesTab.getAttribute("aria-label"), null);
      const dataQueries = () => dom.bridge.invokeCalls.filter(({ cmd }) =>
        cmd.startsWith("settings_get_user_") || cmd === "settings_get_candidate_override_page");
      assert.deepEqual(dataQueries().map(({ cmd, args }) => [cmd, args.layer]), [
        ["settings_get_user_dictionary_page", "permanent"],
      ]);
      assert.equal(mounted.container.querySelector("#user-panel-permanent").hidden, false);
      assert.equal(mounted.container.querySelector("#user-panel-frequency").hidden, true);

      await act(async () => {
        permanentTab.focus();
        permanentTab.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
      });
      await flushUi(2);
      assert.equal(frequencyTab.getAttribute("aria-selected"), "true");
      assert.equal(dom.document.activeElement, frequencyTab);
      assert.deepEqual(dataQueries().map(({ args }) => args.layer), ["permanent", "frequency"]);

      await clickElement(permanentTab);
      const sortSelect = mounted.container.querySelector('select[aria-label="用户词典记忆排序方式"]');
      const searchInput = mounted.container.querySelector('input[aria-label="搜索用户词典记忆词条"]');
      const setSelectValue = Object.getOwnPropertyDescriptor(dom.window.HTMLSelectElement.prototype, "value").set;
      await act(async () => {
        setSelectValue.call(sortSelect, "alphabetical");
        sortSelect.dispatchEvent(new dom.window.Event("change", { bubbles: true }));
      });
      await flushUi();
      const beforeSearch = pageQueries.length;
      const setInputValue = Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value").set;
      await act(async () => {
        setInputValue.call(searchInput, "词条");
        searchInput.dispatchEvent(new dom.window.InputEvent("input", { bubbles: true, inputType: "insertText", data: "词条" }));
      });
      await act(async () => {
        await new Promise((resolvePromise) => setTimeout(resolvePromise, 230));
      });
      await flushUi(4);
      await clickElement(mounted.container.querySelector('button[aria-label="下一页：用户词典记忆"]'));
      await flushUi();
      assert.equal(sortSelect.value, "alphabetical");
      assert.equal(searchInput.value, "词条");
      assert.deepEqual(pageQueries.slice(beforeSearch).map(({ offset, pageSize }) => [offset, pageSize]), [[0, 8], [8, 8]]);
      await clickElement(frequencyTab);
      permanentEntries.push({ code: "unrelated", text: "别的词", frequency: 1 });
      await clickElement(permanentTab);
      assert.equal(permanentTab.getAttribute("aria-label"), "永久词条，11 条");
      assert.equal(mounted.container.querySelector("#user-panel-permanent select").value, "alphabetical");
      assert.equal(mounted.container.querySelector("#user-panel-permanent input").value, "词条");
      assert.match(mounted.container.querySelector("#user-panel-permanent").textContent, /第 2 \/ 2 页/);
      assert.deepEqual(pageQueries.findLast(({ pageSize }) => pageSize > 0), { layer: "permanent", offset: 8, pageSize: 8, sort: "alphabetical", search: "词条" });

      const clearButton = mounted.container.querySelector("#clear-permanent");
      assert.match(clearButton.textContent, /清空永久词条/);
      assert.match(mounted.container.querySelector("#clear-permanent-description").textContent, /候选干预不受影响/);
      await clickElement(clearButton);
      await flushUi(2);
      const clearDialog = mounted.container.querySelector("dialog.confirm-dialog");
      assert.match(clearDialog.textContent, /清空永久词条（11 条）/);
      assert.match(clearDialog.textContent, /候选干预不受影响/);
      await clickElement(clearDialog.querySelector(".confirm-cancel"));

      const beforeRefresh = dataQueries().length;
      await clickElement(mounted.container.querySelector("#user-refresh"));
      await flushUi(5);
      const refreshed = dataQueries().slice(beforeRefresh);
      assert.deepEqual(refreshed.map(({ args }) => [args.layer, args.pageSize]), [["permanent", 8], ["permanent", 0]]);
      assert.equal(candidateQueries, 0);
      await clickElement(mounted.container.querySelector("#user-tab-bigram"));
      await clickElement(overridesTab);
      await act(async () => { stalePage.reject(new Error("stale tab error")); });
      assert.doesNotMatch(mounted.container.textContent, /stale tab error/);
      assert.match(mounted.container.querySelector("#user-panel-overrides").textContent, /北京/);
      assert.equal(candidateQueries, 1);
      assert.equal(overridesTab.getAttribute("aria-label"), "候选干预，2 条");
      assert.equal(permanentTab.getAttribute("aria-label"), "永久词条，11 条");
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
