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

async function mountSettings(dom, { versionProbe = false } = {}) {
  const React = await import("react");
  const {
    store: { SettingsProvider, useSettings },
    app: { SettingsApp },
  } = await loadUiModules({
    store: "src/settings/store.tsx",
    app: "src/settings/SettingsApp.tsx",
  });
  let content = React.createElement(SettingsApp);
  if (versionProbe) {
    const Probe = () => React.createElement(
      "span",
      { id: "probe-version" },
      useSettings().engineStatus?.engine_version ?? "none",
    );
    content = React.createElement(React.Fragment, null, content, React.createElement(Probe));
  }
  return mountReact(React.createElement(SettingsProvider, null, content));
}

async function withSettings(handler, run) {
  const dom = installUiDom({ invokeHandler: handler });
  try {
    const mounted = await mountSettings(dom);
    try {
      await run({ dom, mounted });
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
}

test("appearance draft and pending restart survive navigation, save, failure, and retry", async () => {
  const state = createSampleSettings();
  let restartFails = true;
  let resolveRestart;
  await withSettings(async (cmd, args) => {
    if (cmd === "settings_get_state") return state;
    if (cmd === "settings_get_engine_status") return null;
    if (cmd === "settings_take_pending_section") return null;
    if (cmd === "settings_update") {
      if (args.change.type === "learning") state.learning_enabled = args.change.enabled;
      if (args.change.type === "candidate_ui") state.candidate_ui = args.change.config;
      return structuredClone(state);
    }
    if (cmd === "settings_restart_engine") {
      if (restartFails) throw new Error("restart failed");
      return new Promise((resolve) => { resolveRestart = resolve; });
    }
    return undefined;
  }, async ({ mounted }) => {
    await flushUi(4);
    const find = (selector) => mounted.container.querySelector(selector);
    const navigate = (label) =>
      clickElement([...mounted.container.querySelectorAll(".nav-item")]
        .find((item) => item.textContent.includes(label)));

    await navigate("候选框外观");
    await setSelectValue(find("#candidate-layout"), "vertical");
    await navigate("输入配置");
    await clickElement(find("#learning-toggle"));
    await flushUi();
    assert.ok(find(".restart-notice"));

    await navigate("候选框外观");
    assert.equal(find("#candidate-layout").value, "vertical");
    await clickElement(find(".appearance-actions .primary-button"));
    await flushUi();
    assert.equal(state.candidate_ui.layout, "vertical");
    assert.ok(find(".restart-notice"));

    const shell = find(".settings-shell");
    await clickElement(find(".restart-notice button"));
    await flushUi();
    assert.ok(find(".restart-notice"), "a failed restart keeps the notice visible");
    assert.equal(shell.hasAttribute("inert"), false);

    restartFails = false;
    await clickElement(find(".restart-notice button"));
    assert.equal(shell.hasAttribute("inert") || shell.inert === true, true);
    await act(async () => resolveRestart({ engine_version: "test" }));
    await flushUi(4);
    assert.equal(find(".restart-notice"), null);
    assert.equal(shell.hasAttribute("inert"), false);
    assert.match(find('.toast[role="status"]')?.textContent ?? "", /引擎已重启/);
  });
});

test("corrupt config recovers into the settings shell and privacy navigation", async () => {
  const state = createSampleSettings();
  let corrupted = true;
  await withSettings(async (cmd) => {
    if (cmd === "settings_get_state") {
      if (corrupted) throw new Error("corrupt config");
      return state;
    }
    if (cmd === "settings_get_engine_status") return null;
    if (cmd === "settings_take_pending_section") return null;
    if (cmd === "settings_get_recovery_state") {
      return [{ file: "runtime", name: "config.json", kind: "InvalidConfig", location: "行 2，列 4" }];
    }
    if (cmd === "settings_restore_config") {
      corrupted = false;
      return { backup_path: "C:\\temp\\config.json.bak", engine_applied: true };
    }
    return undefined;
  }, async ({ mounted }) => {
    await flushUi(4);
    assert.equal(mounted.container.querySelector(".settings-nav"), null);
    assert.match(mounted.container.querySelector('[role="alert"]')?.textContent ?? "", /corrupt config/);

    const restoreButton = [...mounted.container.querySelectorAll("button")]
      .find((button) => button.textContent?.includes("备份并恢复此文件"));
    await clickElement(restoreButton);
    await flushUi(4);
    assert.ok(mounted.container.querySelector(".settings-nav"));

    const systemNav = [...mounted.container.querySelectorAll(".nav-item")]
      .find((button) => button.textContent?.includes("系统设置"));
    await clickElement(systemNav);
    const privacy = mounted.container.querySelector('section[aria-labelledby="privacy-heading"]');
    assert.match(privacy?.textContent ?? "", /隐私边界/);
    await clickElement(privacy.querySelector("button"));
    assert.match(mounted.container.querySelector("h1")?.textContent ?? "", /用户词典/);
  });
});

test("SettingsApp polls only while visible and keeps restart status over a stale poll", async () => {
  const initial = Promise.withResolvers();
  let pending;
  let statusCalls = 0;
  const dom = installUiDom({
    invokeHandler: async (cmd) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_window_visible") return initial.promise;
      if (cmd === "settings_take_pending_section") return null;
      if (cmd === "settings_get_engine_status") {
        statusCalls += 1;
        return pending ? pending.promise : { engine_version: "running" };
      }
      if (cmd === "settings_restart_engine") return { engine_version: "restarted" };
      return undefined;
    },
  });
  const timers = new Map();
  dom.window.setInterval = (tick, ms) => { timers.set(tick, ms); return tick; };
  dom.window.clearInterval = (timer) => timers.delete(timer);
  const show = (visible) => act(async () => dom.bridge.emit("settings-visibility", visible));
  try {
    const mounted = await mountSettings(dom, { versionProbe: true });
    try {
      await show(false);
      await act(async () => initial.resolve(true));
      await flushUi();
      assert.equal(statusCalls, 0, "an older startup snapshot cannot restart a hidden poll");
      assert.equal(timers.size, 0);

      await show(true);
      await show(true);
      assert.equal(statusCalls, 1);
      assert.deepEqual([...timers.values()], [5000]);

      pending = Promise.withResolvers();
      const stalePoll = pending;
      await act(async () => [...timers.keys()][0]());
      await flushUi();
      assert.equal(statusCalls, 2);
      await show(false);
      assert.equal(timers.size, 0);
      await show(true);
      assert.equal(statusCalls, 2, "a reopen cannot start a concurrent poll");

      await clickElement(mounted.container.querySelector("#restart-engine"));
      await flushUi(4);
      assert.equal(mounted.container.querySelector("#probe-version").textContent, "restarted");
      assert.match(mounted.container.querySelector(".sidebar-engine-status").textContent, /运行中/);

      pending = undefined;
      await act(async () => stalePoll.resolve({ engine_version: "stale" }));
      await flushUi();
      assert.equal(mounted.container.querySelector("#probe-version").textContent, "restarted");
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

test("dictionary removal confirms once, batches filenames, and reloads after a failure", async () => {
  const files = ["a.dict.yaml", "b.dict.yaml", "c.dict.yaml"];
  const state = createSampleSettings({
    dictionaries: files.map((file) => ({ file, name: "同名词库", rows: 1, stale: false })),
  });
  const requests = [];
  await withSettings(async (cmd, args) => {
    if (cmd === "settings_get_state") return structuredClone(state);
    if (cmd === "settings_get_engine_status") return null;
    if (cmd === "settings_take_pending_section") return "dictionaries";
    if (cmd === "settings_update") {
      requests.push(args.change);
      state.dictionaries = state.dictionaries.filter(({ file }) => !args.change.files.includes(file));
      if (requests.length === 1) throw { code: "dictionary_removed_restart_failed" };
      return structuredClone(state);
    }
    return undefined;
  }, async ({ dom, mounted }) => {
    await flushUi(4);
    const boxes = () => mounted.container.querySelectorAll(".dictionary-row input");
    const remove = () => mounted.container.querySelector(".dictionary-actions .text-danger");
    const prompts = [];
    dom.window.confirm = (message) => prompts.push(message) !== 1;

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
  });
});

test("SettingsApp holds one inert overlay during model removal and UserPage deletes per layer", async () => {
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
  let resolveRemove;
  await withSettings(async (cmd, args) => {
    if (cmd === "settings_get_state") return structuredClone(state);
    if (cmd === "settings_get_engine_status") return null;
    if (cmd === "settings_take_pending_section") return null;
    if (cmd === "settings_update" && args.change.type === "remove_octagram_model") {
      return new Promise((resolve) => {
        resolveRemove = () => {
          state = { ...state, octagram_model: null };
          resolve(structuredClone(state));
        };
      });
    }
    if (cmd === "settings_get_user_dictionary_page") {
      pageQueries.push({ layer: args.layer, offset: args.offset });
      const rows = args.layer === "permanent" ? permanentEntries : frequencyEntries;
      return { total_count: rows.length, entries: rows.slice(args.offset, args.offset + args.pageSize) };
    }
    if (cmd === "settings_delete_user_entry") {
      deleteRequests.push(args);
      const retain = (entry) => !(entry.code === args.code && entry.text === args.text);
      if (args.layer === "permanent") permanentEntries = permanentEntries.filter(retain);
      else frequencyEntries = frequencyEntries.filter(retain);
      return true;
    }
    return undefined;
  }, async ({ mounted }) => {
    await flushUi(4);
    const nav = (label) => clickElement([...mounted.container.querySelectorAll(".nav-item")]
      .find((button) => button.textContent?.includes(label)));

    await nav("语言模型");
    await clickElement(mounted.container.querySelector(".octagram-remove"));
    assert.equal(mounted.container.querySelectorAll(".dictionary-import-overlay").length, 1);
    const shell = mounted.container.querySelector(".settings-shell");
    assert.equal(shell.hasAttribute("inert") || shell.inert === true, true);
    await act(async () => resolveRemove());
    await flushUi(4);
    assert.equal(mounted.container.querySelectorAll(".dictionary-import-overlay").length, 0);
    assert.equal(shell.hasAttribute("inert"), false);

    await nav("用户词典");
    await flushUi(4);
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
  });
});

test("UserPage merges imported data, clears each dataset, and recovers from offline refresh", async () => {
  const path = "C:/备份/用户.json";
  const entries = [];
  const frequency = [];
  const bigrams = [];
  const overrides = [];
  const scopes = [];
  let offline = false;
  let selected = null;
  let failImport = false;
  let resolveClear = null;
  let clearCalls = 0;
  await withSettings(async (cmd, args) => {
    if (cmd === "settings_get_state") return createSampleSettings();
    if (cmd === "settings_get_engine_status") return null;
    if (cmd === "settings_take_pending_section") return null;
    if (offline && (
      cmd === "settings_get_user_dictionary_page"
      || cmd === "settings_get_user_context_bigram_page"
      || cmd === "settings_get_candidate_override_page"
    )) return null;
    if (cmd === "settings_get_user_dictionary_page") {
      const rows = args.layer === "permanent" ? entries : frequency;
      return { total_count: rows.length, entries: rows.slice() };
    }
    if (cmd === "settings_get_candidate_override_page") {
      return { total_count: overrides.length, entries: overrides.slice() };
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
      bigrams.push(
        { previous_word: "今天", next_word: "天气", frequency: 7 },
        { previous_word: "明天", next_word: "见", frequency: 2 },
      );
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
  }, async ({ dom, mounted }) => {
    await flushUi(4);
    const find = (selector) => mounted.container.querySelector(selector);
    const userNav = [...mounted.container.querySelectorAll(".nav-item")]
      .find((item) => item.textContent.includes("用户词典"));
    await clickElement(userNav);
    await flushUi(4);
    const importButton = find("#user-restore");
    const exportButton = find("#user-export");

    const permanentTab = find("#user-tab-permanent");
    await act(async () => {
      permanentTab.focus();
      permanentTab.dispatchEvent(new dom.window.KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
    });
    await flushUi(2);
    assert.equal(find("#user-tab-frequency").getAttribute("aria-selected"), "true");
    assert.equal(dom.document.activeElement, find("#user-tab-frequency"));
    await clickElement(permanentTab);
    await flushUi(2);

    await clickElement(importButton);
    await flushUi();
    assert.equal(dom.bridge.invokeCalls.some(({ cmd }) => cmd === "settings_import_user_data"), false);

    selected = path;
    await clickElement(importButton);
    await flushUi(4);
    assert.match(mounted.container.textContent, /新增 3 条，更新 2 条/);
    assert.match(find("#user-table-permanent").textContent, /自词/);
    assert.equal(find("#user-table-permanent .user-probation").textContent, "试用");

    await clickElement(exportButton);
    await flushUi(4);
    assert.match(mounted.container.textContent, /用户数据已备份/);

    failImport = true;
    await clickElement(importButton);
    await flushUi(4);
    assert.match(mounted.container.textContent, /无法解析用户数据/);
    assert.match(find("#user-table-permanent").textContent, /自词/);

    await clickElement(find("#user-tab-frequency"));
    await flushUi();
    assert.match(find("#user-table-frequency").textContent, /天气/);
    await clickElement(find("#user-tab-overrides"));
    await flushUi();
    assert.match(find("#user-panel-overrides").textContent, /你好/);
    await clickElement(find("#user-tab-bigram"));
    await flushUi();
    assert.equal(find("#user-tab-bigram .user-tab-count").textContent, "2");
    assert.match(find("#user-table-bigram").textContent, /今天天气7明天见2/);
    await setSelectValue(find("#user-panel-bigram select"), "alphabetical");
    const search = find("#user-panel-bigram input");
    await act(async () => {
      search.value = "天气";
      search.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    await act(async () => new Promise((resolve) => setTimeout(resolve, 230)));
    await flushUi();
    const query = dom.bridge.invokeCalls.findLast(({ cmd, args }) =>
      cmd === "settings_get_user_context_bigram_page" && args.pageSize > 0);
    assert.deepEqual(query.args, { offset: 0, pageSize: 8, sort: "alphabetical", search: "天气" });
    assert.doesNotMatch(find("#user-table-bigram").textContent, /明天/);
    await clickElement(find("#user-table-bigram .row-menu"));
    await flushUi();
    assert.equal(find("#user-tab-bigram .user-tab-count").textContent, "1");
    assert.match(find("#user-table-bigram").textContent, /没有匹配/);

    await clickElement(find("#user-tab-permanent"));
    await flushUi();
    const activeClear = () => {
      const buttons = mounted.container.querySelectorAll('[role="tabpanel"]:not([hidden]) .user-danger-zone button');
      assert.equal(buttons.length, 1);
      return buttons[0];
    };
    const clearButton = activeClear();
    assert.equal(clearButton.textContent, "清空永久词条");
    const dialog = () => mounted.container.querySelector("dialog.confirm-dialog");
    const focusIs = (element) => dom.document.activeElement === element;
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
    assert.ok(dom.modalDialogs.includes(dialog()));
    assert.ok(focusIs(dialog().querySelector(".confirm-cancel")));
    await dispatchCancel();
    assert.equal(dialog(), null);
    assert.ok(focusIs(clearButton));
    assert.equal(clearCalls, 0);

    await openDialog();
    await clickElement(dialog().querySelector(".confirm-cancel"));
    assert.equal(dialog(), null);
    assert.ok(focusIs(clearButton));
    assert.equal(clearCalls, 0);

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
    await act(async () => resolveClear());
    await flushUi(4);
    assert.equal(clearCalls, 1);
    assert.equal(dialog(), null);
    assert.equal(clearButton.disabled, true);
    assert.match(mounted.container.textContent, /永久词条已清空/);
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
    assert.match(find("#user-panel-overrides").textContent, /引擎服务不可用/);
    assert.ok(importButton.disabled && exportButton.disabled && activeClear().disabled);

    await clickElement(find("#user-tab-frequency"));
    await flushUi(4);
    assert.match(find("#user-panel-frequency").textContent, /引擎服务不可用/);
    offline = false;
    await clickElement(find("#user-panel-frequency .empty-state button"));
    await flushUi(4);
    assert.match(find("#user-table-frequency").textContent, /天气/);
    assert.equal(find("#user-export").disabled, false);
  });
});

test("closing waits for a second save still queued behind the first", async () => {
  const React = await import("react");
  const saves = [];
  const dom = installUiDom({ invokeHandler(cmd) {
    if (cmd === "settings_get_state") return createSampleSettings();
    if (cmd === "settings_update") {
      const save = Promise.withResolvers();
      saves.push(save);
      return save.promise;
    }
  } });
  let mounted;
  try {
    const {
      store: { SettingsProvider, useSettings },
      ipc: { finishSettingsRequests },
    } = await loadUiModules({ store: "src/settings/store.tsx", ipc: "src/ipc.ts" });
    let update;
    function Probe() {
      update = useSettings().update;
      return null;
    }
    mounted = await mountReact(React.createElement(SettingsProvider, null, React.createElement(Probe)));
    const first = update({ type: "reranker", enabled: false });
    const second = update({ type: "reranker", enabled: true });
    await flushUi(1);
    assert.equal(saves.length, 1);
    let closed = false;
    const closing = finishSettingsRequests().then(() => { closed = true; });
    await act(async () => {
      saves[0].resolve({ reranker_enabled: false });
      await first;
    });
    assert.equal(saves.length, 2);
    assert.equal(closed, false);
    await act(async () => {
      saves[1].resolve({ reranker_enabled: true });
      await second;
    });
    await closing;
    assert.equal(closed, true);
  } finally {
    await mounted?.unmount();
    await dom.cleanup();
  }
});
