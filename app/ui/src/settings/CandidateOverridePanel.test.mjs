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
  setSelectValue,
} from "../test-support.mjs";

test("CandidateOverridePanel clears one override and retries a failed clear-all", async () => {
  let entries = [
    { code: "nihao", text: "你好", kind: "blocked", weight: 0 },
    { code: "beijing", text: "北京", kind: "pinned", weight: 0 },
  ];
  let resolveClearAll;
  let clearAllCalls = 0;
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_user_data") {
        const req = args.request;
        if (req.op === "list_overrides") {
          return {
            kind: "overrides",
            data: {
              total_count: entries.length,
              entries: entries.slice(req.offset, req.offset + req.page_size),
            },
          };
        }
        if (req.op === "clear_override") {
          entries = entries.filter((entry) => !(entry.code === req.code && entry.text === req.text));
          return { kind: "ack" };
        }
        if (req.op === "clear_overrides") {
          clearAllCalls += 1;
          return new Promise((resolve) => { resolveClearAll = resolve; });
        }
      }
      if (cmd === "settings_update") {
        return createSampleSettings({
          candidate_ui: {
            ...createSampleSettings().candidate_ui,
            candidate_menu_enabled: args.change.candidate_ui.candidate_menu_enabled,
          },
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
      await clickElement(mounted.container.querySelector("#user-tab-overrides"));
      const tab = mounted.container.querySelector("#user-tab-overrides");
      const rows = () => Array.from(mounted.container.querySelectorAll("#user-panel-overrides tbody tr"));
      assert.equal(tab.querySelector(".user-tab-count").textContent, "2");
      assert.deepEqual(rows().map((row) => row.querySelector("td")?.textContent), ["屏蔽", "置顶"]);

      await clickElement(mounted.container.querySelector('button[aria-label="解除 你好 的屏蔽"]'));
      await flushUi(4);
      assert.equal(entries.length, 1);
      assert.deepEqual(rows().map((row) => row.querySelector("td")?.textContent), ["置顶"]);

      const clearButton = mounted.container.querySelector("#overrides-clear");
      const dialog = () => mounted.container.querySelector("dialog.confirm-dialog");
      await act(async () => {
        clearButton.focus();
        clearButton.click();
      });
      await flushUi(2);
      assert.match(dialog().textContent, /永久词条、智能调频与上下文搭配不受影响/);
      const confirmButton = dialog().querySelector(".confirm-confirm");
      await act(async () => {
        confirmButton.click();
        confirmButton.click();
      });
      await flushUi(2);
      assert.equal(clearAllCalls, 1);

      // A failed clear-all keeps the dialog open with an enabled retry action.
      await act(async () => resolveClearAll(null));
      await flushUi(4);
      assert.equal(entries.length, 1);
      const retryButton = dialog().querySelector(".confirm-confirm");
      assert.equal(retryButton.disabled, false);
      assert.equal(retryButton.textContent, "确认清空");
      await clickElement(retryButton);
      assert.equal(clearAllCalls, 2);
      await act(async () => {
        entries = [];
        resolveClearAll({ kind: "ack" });
      });
      await flushUi(4);
      assert.equal(clearAllCalls, 2);
      assert.equal(dialog(), null);
      assert.equal(tab.querySelector(".user-tab-count"), null);
      assert.match(mounted.container.textContent, /暂无候选干预/);
      assert.equal(mounted.container.querySelector("#overrides-clear").disabled, true);

      const menuToggle = mounted.container.querySelector("#candidate-menu-enabled");
      await clickElement(menuToggle);
      await flushUi(4);
      const update = dom.bridge.invokeCalls.filter(({ cmd }) => cmd === "settings_update").at(-1);
      assert.equal(update.args.change.type, "ui");
      assert.equal(update.args.change.candidate_ui.candidate_menu_enabled, false);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("UserPage loads only the active tab and preserves per-tab state across refresh and stale responses", async () => {
  const permanentEntries = Array.from({ length: 10 }, (_, index) => ({
    code: `code${index + 1}`,
    text: `词条${index + 1}`,
    frequency: 10 - index,
  }));
  const pageQueries = [];
  let candidateQueries = 0;
  const staleBigram = Promise.withResolvers();
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_take_pending_section") return null;
      if (cmd === "settings_user_data") {
        const req = args.request;
        if (req.op === "list_bigrams") return staleBigram.promise;
        if (req.op === "list_entries") {
          pageQueries.push(req);
          if (req.layer === "frequency") return { kind: "entries", data: { total_count: 0, entries: [] } };
          const matches = permanentEntries.filter((entry) => `${entry.text} ${entry.code}`.includes(req.search));
          return {
            kind: "entries",
            data: {
              total_count: matches.length,
              entries: matches.slice(req.offset, req.offset + req.page_size),
            },
          };
        }
        if (req.op === "list_overrides") {
          candidateQueries += 1;
          return {
            kind: "overrides",
            data: {
              total_count: 2,
              entries: [
                { code: "nihao", text: "你好", kind: "blocked", weight: 0 },
                { code: "beijing", text: "北京", kind: "pinned", weight: 0 },
              ],
            },
          };
        }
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
      await flushUi(4);
      const find = (selector) => mounted.container.querySelector(selector);
      const dataQueries = () => dom.bridge.invokeCalls.filter(({ cmd, args }) =>
        cmd === "settings_user_data"
        && (args.request.op === "list_entries"
          || args.request.op === "list_bigrams"
          || args.request.op === "list_overrides"));
      assert.deepEqual(dataQueries().map(({ args }) => [args.request.op, args.request.layer]), [
        ["list_entries", "permanent"],
      ]);
      assert.equal(find("#user-tab-permanent").getAttribute("aria-label"), "永久词条，10 条");
      assert.equal(find("#user-panel-frequency"), null);

      const sortSelect = find('select[aria-label="用户词典记忆排序方式"]');
      await setSelectValue(sortSelect, "alphabetical");
      const searchInput = find('input[aria-label="搜索用户词典记忆词条"]');
      await act(async () => {
        Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")
          .set.call(searchInput, "词条");
        searchInput.dispatchEvent(new dom.window.InputEvent("input", { bubbles: true }));
      });
      await act(async () => new Promise((resolve) => setTimeout(resolve, 230)));
      await flushUi(4);
      await clickElement(find('button[aria-label="下一页：用户词典记忆"]'));
      await flushUi();

      await clickElement(find("#user-tab-frequency"));
      permanentEntries.push({ code: "unrelated", text: "别的词", frequency: 1 });
      await clickElement(find("#user-tab-permanent"));
      assert.equal(find("#user-tab-permanent").getAttribute("aria-label"), "永久词条，11 条");
      assert.equal(find("#user-panel-permanent select").value, "alphabetical");
      assert.equal(find("#user-panel-permanent input").value, "词条");
      assert.match(find("#user-panel-permanent").textContent, /第 2 \/ 2 页/);
      assert.deepEqual(pageQueries.findLast(({ page_size }) => page_size > 0), {
        op: "list_entries",
        layer: "permanent",
        offset: 8,
        page_size: 8,
        sort: "alphabetical",
        search: "词条",
      });

      const beforeRefresh = dataQueries().length;
      await clickElement(find("#user-refresh"));
      await flushUi(5);
      const refreshed = dataQueries().slice(beforeRefresh);
      assert.ok(refreshed.length > 0);
      assert.ok(refreshed.every(({ args }) => args.request.layer === "permanent"));
      assert.equal(candidateQueries, 0);

      await clickElement(find("#user-tab-bigram"));
      await clickElement(find("#user-tab-overrides"));
      await act(async () => staleBigram.reject(new Error("stale tab error")));
      await flushUi(2);
      assert.doesNotMatch(mounted.container.textContent, /stale tab error/);
      assert.match(find("#user-panel-overrides").textContent, /北京/);
      assert.equal(candidateQueries, 1);
      assert.equal(find("#user-tab-overrides").getAttribute("aria-label"), "候选干预，2 条");
      assert.equal(find("#user-tab-permanent").getAttribute("aria-label"), "永久词条，11 条");
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
