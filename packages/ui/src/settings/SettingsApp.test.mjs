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

test("appearance draft and pending restart survive navigation until saved or restarted", async () => {
  const state = createSampleSettings();
  let restartFails = true;
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return state;
      if (cmd === "settings_update") {
        if (args.change.type === "learning") state.learning_enabled = args.change.enabled;
        if (args.change.type === "candidate_ui") state.candidate_ui = args.change.config;
        return structuredClone(state);
      }
      if (cmd === "settings_restart_engine") {
        if (restartFails) throw new Error("restart failed");
        return { engine_version: "test", dictionary_size: 1 };
      }
    },
  });
  try {
    const React = await import("react");
    const { store: { SettingsProvider }, app: { SettingsApp } } = await loadUiModules({
      store: "src/settings/store.tsx",
      app: "src/settings/SettingsApp.tsx",
    });
    const mounted = await mountReact(React.createElement(SettingsProvider, null, React.createElement(SettingsApp)));
    try {
      await flushUi(4);
      const find = (selector) => mounted.container.querySelector(selector);
      const navigate = (name) => clickElement([...mounted.container.querySelectorAll(".nav-item")].find((item) => item.textContent.includes(name)));
      await navigate("候选框外观");
      await setSelectValue(find("#candidate-layout"), "vertical");
      await navigate("用户词典");
      await clickElement(find("#user-tab-overrides"));
      await clickElement(find("#candidate-menu-enabled"));
      await flushUi();
      assert.equal(find(".restart-notice"), null);
      await navigate("输入配置");
      await clickElement(find("#learning-toggle"));
      await flushUi();
      assert.ok(find(".restart-notice"));
      await navigate("候选框外观");
      assert.equal(find("#candidate-layout").value, "vertical");
      await clickElement(find(".appearance-actions .primary-button"));
      await flushUi();
      assert.equal(state.candidate_ui.layout, "vertical");
      assert.equal(state.candidate_ui.candidate_menu_enabled, false);
      await clickElement(find(".restart-notice button"));
      await flushUi();
      assert.ok(find(".restart-notice"));
      restartFails = false;
      await clickElement(find(".restart-notice button"));
      await flushUi();
      assert.equal(find(".restart-notice"), null);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("SettingsApp handles navigation, inert restart blocking, and corrupt-config recovery", async () => {
  let state = createSampleSettings();
  let corrupted = true;
  let resolveRestart;
  const issue = {
    file: "runtime",
    name: "config.json",
    kind: "InvalidConfig",
    location: "行 2，列 4",
  };

  const dom = installUiDom({
    invokeHandler: async (cmd) => {
      if (cmd === "settings_get_state") {
        if (corrupted) {
          throw new Error("corrupt config");
        }
        return state;
      }
      if (cmd === "settings_get_recovery_state") return [issue];
      if (cmd === "settings_restore_config") {
        corrupted = false;
        return { backup_path: "C:\\temp\\config.json.bak", engine_applied: true };
      }
      if (cmd === "settings_get_engine_status") {
        return {
          engine_version: "0.14.10",
          engine_commit: "abc1234",
          dictionary_size: 1000,
          session_count: 1,
          learning_available: true,
          learning_accepted: 0,
          learning_persisted: 0,
          learning_pending: 0,
        };
      }
      if (cmd === "settings_restart_engine") {
        return new Promise((resolvePromise) => {
          resolveRestart = resolvePromise;
        });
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
      await flushUi(4);

      // 1. Corrupt config enters recovery UI rather than settings shell.
      assert.equal(mounted.container.querySelector(".settings-nav"), null);
      assert.match(mounted.container.querySelector('[role="alert"]')?.textContent ?? "", /corrupt config/);

      const restoreButton = Array.from(mounted.container.querySelectorAll("button"))
        .find((button) => button.textContent?.includes("备份并恢复此文件"));
      await clickElement(restoreButton);
      await flushUi(4);

      // 2. Successful recovery transitions directly into interactive SettingsApp.
      const navButtons = Array.from(mounted.container.querySelectorAll(".settings-nav .nav-item"));
      assert.ok(navButtons.length >= 2);
      assert.match(mounted.container.textContent, /运行中/);

      const privacyCard = 'section[aria-labelledby="privacy-heading"]';
      assert.equal(mounted.container.querySelector(privacyCard), null);
      const systemNav = navButtons.find((btn) => btn.textContent?.includes("系统设置"));
      await clickElement(systemNav);
      const privacy = mounted.container.querySelector(privacyCard);
      assert.match(privacy?.textContent ?? "", /隐私边界/);
      await clickElement(privacy.querySelector("button"));
      assert.match(mounted.container.querySelector("h1")?.textContent ?? "", /用户词典/);

      const appearanceNav = navButtons.find((btn) => btn.textContent?.includes("候选框外观"));
      await clickElement(appearanceNav);
      assert.equal(appearanceNav.getAttribute("aria-current"), "page");

      // 3. Restarting engine marks main shell `inert` until restart settles.
      const restartButton = mounted.container.querySelector("#restart-engine");
      const shell = mounted.container.querySelector(".settings-shell");
      await clickElement(restartButton);
      assert.equal(shell.hasAttribute("inert") || shell.inert === true, true);

      await act(async () => {
        resolveRestart({
          engine_version: "0.14.10",
          engine_commit: "abc1234",
          dictionary_size: 1000,
          session_count: 1,
          learning_available: true,
          learning_accepted: 0,
          learning_persisted: 0,
          learning_pending: 0,
        });
      });
      await flushUi(4);
      assert.equal(shell.hasAttribute("inert"), false);
      assert.match(mounted.container.querySelector('.toast[role="status"]')?.textContent ?? "", /引擎已重启/);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("SettingsApp polls only while visible and coalesces a reopen during an old poll", async () => {
  const initial = Promise.withResolvers();
  let pending;
  let calls = 0;
  const dom = installUiDom({
    invokeHandler: async (cmd) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_window_visible") return initial.promise;
      if (cmd === "settings_get_engine_status") {
        calls++;
        return pending ? pending.promise : { engine_version: "running" };
      }
    },
  });
  const timers = new Map();
  dom.window.setInterval = (tick, ms) => { timers.set(tick, ms); return tick; };
  dom.window.clearInterval = (timer) => timers.delete(timer);
  const show = (visible) => act(async () => { dom.bridge.emit("settings-visibility", visible); });
  try {
    const React = await import("react");
    const { store: { SettingsProvider }, app: { SettingsApp } } = await loadUiModules({
      store: "src/settings/store.tsx",
      app: "src/settings/SettingsApp.tsx",
    });
    const mounted = await mountReact(React.createElement(SettingsProvider, null, React.createElement(SettingsApp)));
    try {
      await show(false);
      await act(async () => { initial.resolve(true); });
      assert.equal(calls, 0, "an older startup snapshot cannot restart a hidden poll");
      assert.equal(timers.size, 0);
      await show(true);
      await show(true);
      assert.equal(calls, 1);
      assert.deepEqual([...timers.values()], [5000]);

      for (const hideAgain of [false, true]) {
        pending = Promise.withResolvers();
        await act(async () => { [...timers.keys()][0](); });
        const before = calls;
        await show(false);
        assert.equal(timers.size, 0);
        await show(true);
        assert.equal(calls, before, "no concurrent engine requests");
        if (hideAgain) await show(false);
        await act(async () => { pending.resolve(null); pending = undefined; });
        assert.equal(calls, before + (hideAgain ? 0 : 1));
        assert.match(mounted.container.querySelector(".sidebar-engine-status").textContent, /运行中/);
      }
      await show(true);
      assert.equal(timers.size, 1);
    } finally {
      await mounted.unmount();
    }
    assert.equal(timers.size, 0);
    await show(true);
    assert.equal(timers.size, 0);
  } finally {
    await dom.cleanup();
  }
});

test("SettingsProvider keeps restart status when an older poll resolves later", async () => {
  const staleStatus = { engine_version: "stale", engine_commit: "old", dictionary_size: 1, session_count: 1, learning_available: true, learning_accepted: 0, learning_persisted: 0, learning_pending: 0 };
  const restartedStatus = { engine_version: "restarted", engine_commit: "new", dictionary_size: 2, session_count: 1, learning_available: true, learning_accepted: 0, learning_persisted: 0, learning_pending: 0 };
  const pendingStatus = Promise.withResolvers();
  let statusCalls = 0;
  const dom = installUiDom({
    invokeHandler: async (cmd) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_get_engine_status") {
        statusCalls += 1;
        return statusCalls === 1 ? pendingStatus.promise : staleStatus;
      }
      if (cmd === "settings_restart_engine") return restartedStatus;
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const {
      store: { SettingsProvider, useSettings },
    } = await loadUiModules({ store: "src/settings/store.tsx" });
    function Probe() {
      const { engineStatus, refreshEngineStatus, restartEngine } = useSettings();
      return React.createElement(
        "div",
        { "data-engine-version": engineStatus?.engine_version ?? "none" },
        React.createElement("button", { id: "poll", onClick: () => void refreshEngineStatus() }, "poll"),
        React.createElement("button", { id: "restart", onClick: () => void restartEngine() }, "restart"),
      );
    }

    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(Probe)),
    );
    try {
      await flushUi(4);
      await clickElement(mounted.container.querySelector("#poll"));
      assert.equal(statusCalls, 1);

      await clickElement(mounted.container.querySelector("#restart"));
      assert.equal(mounted.container.firstElementChild?.getAttribute("data-engine-version"), "restarted");

      await act(async () => { pendingStatus.resolve(staleStatus); });
      await flushUi();
      assert.equal(mounted.container.firstElementChild?.getAttribute("data-engine-version"), "restarted");
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("dictionary removal confirms once, batches filenames and reloads after a late failure", async () => {
  const files = ["a.dict.yaml", "b.dict.yaml", "c.dict.yaml"];
  const state = createSampleSettings({
    dictionaries: files.map((file) => ({ file, name: "同名词库", rows: 1, stale: false })),
  });
  const requests = [];
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return structuredClone(state);
      if (cmd === "settings_take_pending_section") return "dictionaries";
      if (cmd === "settings_update") {
        requests.push(args.change);
        state.dictionaries = state.dictionaries.filter(({ file }) => !args.change.files.includes(file));
        if (requests.length === 1) throw { code: "dictionary_removed_restart_failed" };
        return structuredClone(state);
      }
    },
  });
  try {
    const React = await import("react");
    const { store: { SettingsProvider }, app: { SettingsApp } } = await loadUiModules({
      store: "src/settings/store.tsx",
      app: "src/settings/SettingsApp.tsx",
    });
    const mounted = await mountReact(React.createElement(SettingsProvider, null, React.createElement(SettingsApp)));
    try {
      await flushUi(4);
      const boxes = () => mounted.container.querySelectorAll(".dictionary-row input");
      const remove = () => mounted.container.querySelector(".dictionary-actions .text-danger");
      const prompts = [];
      dom.window.confirm = (message) => prompts.push(message) !== 1;
      assert.equal(remove().disabled, true);
      await clickElement(boxes()[0]);
      await clickElement(boxes()[2]);
      assert.equal(remove().textContent, "移除所选（2）");
      await clickElement(remove());
      assert.equal(requests.length, 0);
      assert.ok(prompts[0].includes(files[0]) && prompts[0].includes(files[2]) && !prompts[0].includes(files[1]));
      await clickElement(remove());
      await flushUi();
      assert.deepEqual(requests, [{ type: "remove_dictionary", files: [files[0], files[2]] }]);
      assert.equal(boxes().length, 1);
      assert.equal(remove().disabled, true);
      assert.match(mounted.container.querySelector(".toast").textContent, /^词库已移除，但引擎重启失败/);
      await clickElement(boxes()[0]);
      await clickElement(remove());
      await flushUi();
      assert.match(prompts[2], /移除后词库将为空/);
      assert.deepEqual(requests[1], { type: "remove_dictionary", files: [files[1]] });
      assert.ok(mounted.container.querySelector(".dictionary-empty"));
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("SettingsApp shows a single inert overlay for pause-engine updates and UserPage scopes deletes per layer", async () => {
  let resolveRemove;
  let permanentEntries = Array.from({ length: 9 }, (_, index) => ({
    code: `c${index + 1}`,
    text: `词${index + 1}`,
    frequency: 10 - index,
  }));
  let frequencyEntries = [{ code: "c1", text: "词1", frequency: 5 }];
  const pageQueries = [];
  const deleteRequests = [];
  let state = createSampleSettings({
    octagram_model: { id: "import-model-1", name: "测试模型", bytes: 1024, enabled: true },
  });

  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return structuredClone(state);
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_update" && args.change.type === "remove_octagram_model") {
        return new Promise((resolvePromise) => {
          resolveRemove = () => {
            state = { ...state, octagram_model: null };
            resolvePromise(structuredClone(state));
          };
        });
      }
      if (cmd === "settings_get_user_dictionary_page") {
        pageQueries.push({ layer: args.layer, offset: args.offset });
        if (args.layer === "permanent") {
          return {
            total_count: permanentEntries.length,
            entries: permanentEntries.slice(args.offset, args.offset + args.pageSize),
          };
        }
        return {
          total_count: frequencyEntries.length,
          entries: frequencyEntries.slice(args.offset, args.offset + args.pageSize),
        };
      }
      if (cmd === "settings_delete_user_entry") {
        deleteRequests.push(args);
        const retain = (entry) => !(entry.code === args.code && entry.text === args.text);
        if (args.layer === "permanent") permanentEntries = permanentEntries.filter(retain);
        else frequencyEntries = frequencyEntries.filter(retain);
        return true;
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
      await flushUi(4);
      const navButtons = () => Array.from(mounted.container.querySelectorAll(".settings-nav .nav-item"));
      await clickElement(navButtons().find((btn) => btn.textContent?.includes("语言模型")));
      await clickElement(mounted.container.querySelector(".octagram-remove"));

      assert.equal(mounted.container.querySelectorAll(".dictionary-import-overlay").length, 1);
      const shell = mounted.container.querySelector(".settings-shell");
      assert.equal(shell.hasAttribute("inert") || shell.inert === true, true);

      await act(async () => { resolveRemove(); });
      await flushUi(4);
      assert.equal(mounted.container.querySelectorAll(".dictionary-import-overlay").length, 0);
      assert.equal(shell.hasAttribute("inert"), false);

      await clickElement(navButtons().find((btn) => btn.textContent?.includes("用户词典")));
      await flushUi(4);
      pageQueries.length = 0;

      // Advance permanent table to page 2 (only 1 item), then delete it; frequency must not refresh.
      await clickElement(mounted.container.querySelector('button[aria-label="下一页：用户词典记忆"]'));
      await flushUi();
      pageQueries.length = 0;

      await clickElement(mounted.container.querySelector('button[aria-label="删除用户词典记忆词条 词9"]'));
      await flushUi(4);
      assert.deepEqual(pageQueries, [{ layer: "permanent", offset: 0 }]);
      assert.deepEqual(deleteRequests, [{ layer: "permanent", code: "c9", text: "词9" }]);
      assert.match(mounted.container.textContent, /第 1 \/ 1 页/);

      await clickElement(mounted.container.querySelector("#user-tab-frequency"));
      pageQueries.length = 0;
      await clickElement(mounted.container.querySelector('button[aria-label="删除智能调频记忆词条 词1"]'));
      await flushUi(4);
      assert.deepEqual(pageQueries, [{ layer: "frequency", offset: 0 }]);
      assert.deepEqual(deleteRequests[1], { layer: "frequency", code: "c1", text: "词1" });
      assert.equal(mounted.container.querySelector('button[aria-label="删除智能调频记忆词条 词1"]'), null);
      await clickElement(mounted.container.querySelector("#user-tab-permanent"));
      assert.ok(mounted.container.querySelector('button[aria-label="删除用户词典记忆词条 词1"]'));
      assert.equal(permanentEntries.length, 8);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("UserPage merges JSON, reads restored data on demand and clears each dataset independently", async () => {
  const path = "C:/备份/用户.json";
  const entries = [];
  const frequency = [];
  const bigrams = [];
  const overrides = [];
  const scopes = [];
  let offline = false;
  let selected = null;
  let failImport = false;
  let pendingUpdate;
  let resolveClear = null;
  let clearCalls = 0;
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_update") return pendingUpdate.promise;
      if (offline && (cmd === "settings_get_user_dictionary_page" || cmd === "settings_get_user_context_bigram_page")) return null;
      if (cmd === "settings_get_user_dictionary_page") {
        const rows = args.layer === "permanent" ? entries : frequency;
        return { total_count: rows.length, entries: rows.slice() };
      }
      if (cmd === "settings_get_candidate_override_page") {
        return offline ? null : { total_count: overrides.length, entries: overrides.slice() };
      }
      if (cmd === "settings_get_user_context_bigram_page") {
        const rows = bigrams.filter((row) => row.previous_word.includes(args.search) || row.next_word.includes(args.search));
        return { total_count: rows.length, entries: rows.slice(args.offset, args.offset + args.pageSize) };
      }
      if (cmd === "settings_delete_user_context_bigram") {
        assert.deepEqual(args, { previousWord: "今天", nextWord: "天气" });
        bigrams.shift();
        return true;
      }
      if (cmd === "plugin:dialog|open" || cmd === "plugin:dialog|save") {
        assert.deepEqual(args.options.filters, [{ name: "JSON 文件", extensions: ["json"] }]);
        return selected;
      }
      if (cmd === "settings_import_user_data") {
        assert.equal(args.path, path);
        if (failImport) throw { code: "user_data_import_4005" };
        entries.push({ code: "zici", text: "自词", frequency: 1, probation: true });
        frequency.push({ code: "tianqi", text: "天气", frequency: 3 });
        bigrams.push({ previous_word: "今天", next_word: "天气", frequency: 7 },
          { previous_word: "明天", next_word: "见", frequency: 2 });
        overrides.push({ code: "nihao", text: "你好", kind: "pinned", weight: 1 });
        return {
          permanent: { added: 1, updated: 0, unchanged: 0 },
          frequency: { added: 0, updated: 1, unchanged: 0 },
          context_bigrams: { added: 2, updated: 0, unchanged: 0 },
          overrides: { added: 0, updated: 1, unchanged: 0 },
          reading_conflicts: 0,
        };
      }
      if (cmd === "settings_export_user_data") {
        assert.equal(args.path, path);
        return true;
      }
      if (cmd === "settings_clear_all_candidate_overrides") {
        overrides.length = 0;
        return true;
      }
      if (cmd === "settings_clear_user_dictionary") {
        scopes.push(args.scope);
        if (args.scope === "frequency") {
          frequency.length = 0;
          return true;
        }
        if (args.scope === "context_bigram") {
          bigrams.length = 0;
          return true;
        }
        assert.equal(args.scope, "permanent");
        clearCalls += 1;
        return new Promise((resolve) => {
          resolveClear = () => {
            entries.length = 0;
            resolve(true);
          };
        });
      }
      return null;
    },
  });

  try {
    const React = await import("react");
    const { app: { SettingsApp }, store: { SettingsProvider } } = await loadUiModules({
      app: "src/settings/SettingsApp.tsx",
      store: "src/settings/store.tsx",
    });
    const mounted = await mountReact(React.createElement(SettingsProvider, null, React.createElement(SettingsApp)));
    try {
      await flushUi(4);
      await clickElement([...mounted.container.querySelectorAll(".nav-item")].find((item) => item.textContent.includes("用户词典")));
      await flushUi(4);
      const find = (selector) => mounted.container.querySelector(selector);
      assert.deepEqual(Array.from(find(".user-dictionary-actions").querySelectorAll("button"), (button) => button.textContent),
        ["备份用户数据", "恢复用户数据", "刷新数据"]);
      assert.doesNotMatch(find(".user-page").textContent, /导入词典|导出词典/);
      const activeClear = () => {
        const buttons = mounted.container.querySelectorAll('[role="tabpanel"]:not([hidden]) .user-danger-zone button');
        assert.equal(buttons.length, 1);
        return buttons[0];
      };
      assert.equal(activeClear().disabled, true);
      const importButton = find("#user-restore");
      const exportButton = mounted.container.querySelector("#user-export");
      await clickElement(importButton);
      await flushUi();
      assert.equal(dom.bridge.invokeCalls.some(({ cmd }) => cmd === "settings_import_user_data"), false);

      selected = path;
      // A restore queued behind a settings change must refresh the tab visible at completion.
      await clickElement(find("#user-tab-overrides"));
      pendingUpdate = Promise.withResolvers();
      await clickElement(find("#candidate-menu-enabled"));
      await clickElement(importButton);
      await clickElement(find("#user-tab-permanent"));
      await act(async () => { pendingUpdate.resolve(createSampleSettings()); });
      await flushUi(4);
      assert.match(mounted.container.textContent, /新增 3 条，更新 2 条/);
      assert.match(mounted.container.textContent, /自词/);
      await clickElement(exportButton);
      await flushUi(4);
      assert.match(mounted.container.textContent, /用户数据已备份/);

      failImport = true;
      await clickElement(importButton);
      await flushUi(4);
      assert.match(mounted.container.textContent, /无法解析用户数据/);
      assert.match(mounted.container.textContent, /自词/);

      assert.equal(find("#user-table-permanent .user-probation").textContent, "试用");
      assert.equal(find("#user-tab-bigram .user-tab-count"), null);
      const afterImport = dom.bridge.invokeCalls.slice(dom.bridge.invokeCalls.findIndex(({ cmd }) => cmd === "settings_import_user_data"));
      assert.deepEqual(afterImport.filter(({ cmd }) => cmd.endsWith("_page")).map(({ args }) => args.layer), ["permanent"]);
      assert.equal(find("#user-tab-overrides .user-tab-count"), null);
      await clickElement(find("#user-tab-frequency"));
      assert.match(find("#user-table-frequency").textContent, /天气/);
      await clickElement(find("#user-tab-overrides"));
      assert.match(find("#user-panel-overrides").textContent, /你好/);
      await clickElement(find("#user-tab-bigram"));
      assert.equal(find("#user-tab-bigram .user-tab-count").textContent, "2");
      assert.equal(activeClear().textContent, "清空上下文搭配");
      assert.match(find("#user-table-bigram").textContent, /前词后词频次操作今天天气7明天见2/);
      await setSelectValue(find("#user-panel-bigram select"), "alphabetical");
      const search = find("#user-panel-bigram input");
      await act(async () => {
        search.value = "天气";
        search.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
      });
      await act(async () => { await new Promise((resolve) => setTimeout(resolve, 230)); });
      await flushUi();
      const query = dom.bridge.invokeCalls.findLast(({ cmd, args }) => cmd === "settings_get_user_context_bigram_page" && args.pageSize > 0);
      assert.deepEqual(query.args, { offset: 0, pageSize: 8, sort: "alphabetical", search: "天气" });
      assert.doesNotMatch(find("#user-table-bigram").textContent, /明天/);
      await clickElement(find("#user-table-bigram .row-menu"));
      await flushUi();
      assert.equal(find("#user-tab-bigram .user-tab-count").textContent, "1");
      assert.match(find("#user-table-bigram").textContent, /没有匹配/);
      await clickElement(find("#user-tab-permanent"));
      const clearButton = activeClear();
      assert.equal(clearButton.textContent, "清空永久词条");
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
      assert.equal(clearCalls, 0);

      // Escape closes without clearing and hands focus back to the trigger.
      await dispatchCancel();
      assert.ok(!dialog(), "the dialog closes");
      assert.ok(focusIs(clearButton), "Escape returns focus to the trigger");
      assert.equal(clearCalls, 0);

      await openDialog();
      await clickElement(dialog().querySelector(".confirm-cancel"));
      assert.ok(!dialog(), "the dialog closes");
      assert.ok(focusIs(clearButton), "cancel returns focus to the trigger");
      assert.equal(clearCalls, 0);

      await openDialog();
      await act(async () => {
        dialog().click();
      });
      await flushUi(2);
      assert.ok(!dialog(), "the dialog closes");
      assert.equal(clearCalls, 0);

      // A double click submits once; the busy dialog refuses Escape and cancel.
      await openDialog();
      const confirmButton = dialog().querySelector(".confirm-confirm");
      await act(async () => {
        confirmButton.click();
        confirmButton.click();
      });
      await flushUi(2);
      assert.equal(clearCalls, 1);
      assert.equal(confirmButton.textContent, "正在清空…");
      assert.equal(dialog().querySelector(".confirm-cancel").disabled, true);
      await dispatchCancel();
      assert.ok(dialog());
      await clickElement(dialog().querySelector(".confirm-cancel"));
      assert.ok(dialog());

      await act(async () => {
        resolveClear();
      });
      await flushUi(4);
      assert.equal(clearCalls, 1);
      assert.ok(!dialog(), "the dialog closes");
      assert.equal(clearButton.disabled, true);
      assert.match(mounted.container.textContent, /永久词条已清空/);
      assert.doesNotMatch(mounted.container.textContent, /自词/);
      assert.deepEqual(scopes, ["permanent"]);
      assert.deepEqual([entries.length, frequency.length, bigrams.length, overrides.length], [0, 1, 1, 1]);
      for (const [id, label, expected] of [
        ["frequency", "智能调频", [0, 0, 1, 1]],
        ["bigram", "上下文搭配", [0, 0, 0, 1]],
        ["overrides", "候选干预", [0, 0, 0, 0]],
      ]) {
        await clickElement(find(`#user-tab-${id}`));
        assert.equal(activeClear().textContent, `清空${label}`);
        await clickElement(activeClear());
        assert.match(dialog().textContent, new RegExp(`清空(?:全部)?${label}`));
        await clickElement(dialog().querySelector(".confirm-confirm"));
        await flushUi(4);
        assert.equal(activeClear().disabled, true);
        assert.deepEqual([entries.length, frequency.length, bigrams.length, overrides.length], expected);
      }
      assert.deepEqual(scopes, ["permanent", "frequency", "context_bigram"]);
      offline = true;
      failImport = false;
      await clickElement(importButton);
      await flushUi(4);
      assert.match(mounted.container.textContent, /新增 3 条，更新 2 条。刷新失败，请重新连接/);
      await flushUi(4);
      assert.match(find("#user-panel-overrides").textContent, /引擎服务不可用/);
      assert.ok(importButton.disabled && exportButton.disabled && activeClear().disabled);
      await clickElement(find("#user-tab-bigram"));
      assert.match(find("#user-panel-bigram").textContent, /引擎服务不可用/);
      offline = false;
      await clickElement(find("#user-panel-bigram .empty-state button"));
      await flushUi(4);
      assert.match(find("#user-table-bigram").textContent, /今天天气/);
      await clickElement(find("#user-tab-overrides"));
      assert.match(find("#user-panel-overrides").textContent, /你好/);
      assert.equal(find("#overrides-clear").disabled, false);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("SettingsApp switches to full-window guide on pending section or settings-navigate event without altering normal startup", async () => {
  const state = createSampleSettings();
  let pendingSection = "guide";
  const dom = installUiDom({
    invokeHandler: async (cmd) => {
      if (cmd === "settings_get_state") return structuredClone(state);
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_take_pending_section") {
        const next = pendingSection;
        pendingSection = null;
        return next;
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

    // Cold-start pending "guide" section enters full-window GuidePage without settings sidebar.
    const coldMounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(SettingsApp)),
    );
    try {
      await flushUi(4);
      assert.equal(coldMounted.container.querySelector(".settings-nav"), null);
      assert.ok(coldMounted.container.querySelector(".guide-shell"));
      assert.match(coldMounted.container.textContent, /欢迎使用 Yivacy IME/);

      await clickElement(coldMounted.container.querySelector(".guide-skip-button"));
      await flushUi();
      assert.equal(coldMounted.container.querySelector(".guide-shell"), null);
      assert.ok(coldMounted.container.querySelector(".settings-nav"));
    } finally {
      await coldMounted.unmount();
    }

    // Without pending section, SettingsApp stays on "overview" until warm settings-navigate arrives.
    const warmMounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(SettingsApp)),
    );
    try {
      await flushUi(4);
      const navButtons = Array.from(warmMounted.container.querySelectorAll(".settings-nav .nav-item"));
      const overviewNav = navButtons.find((btn) => btn.textContent?.includes("输入配置"));
      assert.equal(overviewNav?.getAttribute("aria-current"), "page");
      assert.equal(navButtons.some((btn) => btn.textContent?.includes("使用引导")), false);

      await act(async () => {
        dom.bridge.emit("settings-navigate", "guide");
      });
      await flushUi();
      assert.ok(warmMounted.container.querySelector(".guide-shell"));
      assert.equal(warmMounted.container.querySelector(".settings-nav"), null);
    } finally {
      await warmMounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
