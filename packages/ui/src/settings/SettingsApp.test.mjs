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
    tauri: true,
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
      assert.match(mounted.container.querySelector('[role="status"]')?.textContent ?? "", /引擎已重启/);
    } finally {
      await mounted.unmount();
    }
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
    tauri: true,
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
      await flushUi(3);
      assert.equal(mounted.container.firstElementChild?.getAttribute("data-engine-version"), "restarted");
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
  const pageQueries = [];
  let state = createSampleSettings({
    octagram_model: { id: "import-model-1", name: "测试模型", bytes: 1024, enabled: true },
  });

  const dom = installUiDom({
    tauri: true,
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
      if (cmd === "settings_get_user_dictionary_counts") {
        return { permanent_count: permanentEntries.length, frequency_count: 1 };
      }
      if (cmd === "settings_get_user_dictionary_page") {
        pageQueries.push({ layer: args.layer, offset: args.offset });
        if (args.layer === "permanent") {
          return {
            layer: "permanent",
            offset: args.offset,
            total_count: permanentEntries.length,
            entries: permanentEntries.slice(args.offset, args.offset + args.pageSize),
          };
        }
        return {
          layer: "frequency",
          offset: args.offset,
          total_count: 1,
          entries: [{ code: "ni", text: "你", frequency: 5 }],
        };
      }
      if (cmd === "settings_delete_user_entry" && args.layer === "permanent") {
        permanentEntries = permanentEntries.filter(
          (entry) => !(entry.code === args.code && entry.text === args.text),
        );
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
      await flushUi(3);
      pageQueries.length = 0;

      await clickElement(mounted.container.querySelector('button[aria-label="删除用户词典记忆词条 词9"]'));
      await flushUi(4);
      assert.deepEqual(pageQueries, [{ layer: "permanent", offset: 0 }]);
      assert.match(mounted.container.textContent, /第 1 \/ 1 页/);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("UserPage imports and exports permanent dictionary files and handles cancel and errors", async () => {
  const path = "C:\\词典\\用户.dict.yaml";
  const entries = [];
  let selected = null;
  let failImport = false;
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return createSampleSettings();
      if (cmd === "settings_get_user_dictionary_counts") {
        return { permanent_count: entries.length, frequency_count: 0 };
      }
      if (cmd === "settings_get_user_dictionary_page") {
        const rows = args.layer === "permanent" ? entries.slice() : [];
        return { layer: args.layer, offset: args.offset, total_count: rows.length, entries: rows };
      }
      if (cmd === "plugin:dialog|open" || cmd === "plugin:dialog|save") {
        assert.deepEqual(args.options.filters, [{ name: "词典文件", extensions: ["yaml"] }]);
        return selected;
      }
      if (cmd === "settings_import_user_dictionary") {
        assert.equal(args.path, path);
        if (failImport) throw { code: "user_dictionary_invalid_source" };
        entries.push({ code: "zici", text: "自词", frequency: 1 });
        return { added: 1, frequency_updates: 4, duplicates: 2, unsupported: 3 };
      }
      if (cmd === "settings_export_user_dictionary") {
        assert.equal(args.path, path);
        return 0;
      }
      if (cmd === "settings_clear_user_dictionary") {
        assert.equal(args.scope, "all");
        entries.length = 0;
        return true;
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
      const importButton = mounted.container.querySelector("#user-dictionary-import");
      const exportButton = mounted.container.querySelector("#user-dictionary-export");
      await clickElement(importButton);
      await flushUi(3);
      assert.equal(dom.bridge.invokeCalls.some(({ cmd }) => cmd === "settings_import_user_dictionary"), false);

      selected = path;
      await clickElement(importButton);
      await flushUi(4);
      assert.match(mounted.container.textContent, /新增 1 条，计入调频 4 条，跳过重复 2 条、不支持 3 条/);
      assert.match(mounted.container.textContent, /自词/);
      await clickElement(exportButton);
      await flushUi(4);
      assert.match(mounted.container.textContent, /词典已导出/);

      failImport = true;
      await clickElement(importButton);
      await flushUi(4);
      assert.match(mounted.container.textContent, /无法解析词典文件/);
      assert.match(mounted.container.textContent, /自词/);

      const clearButton = mounted.container.querySelector("#user-clear");
      await clickElement(clearButton);
      await flushUi(2);
      assert.ok(mounted.container.querySelector(".confirm-card"));
      assert.equal(dom.bridge.invokeCalls.some(({ cmd }) => cmd === "settings_clear_user_dictionary"), false);

      await clickElement(mounted.container.querySelector(".confirm-cancel"));
      await flushUi(2);
      assert.equal(mounted.container.querySelector(".confirm-card"), null);
      assert.equal(dom.bridge.invokeCalls.some(({ cmd }) => cmd === "settings_clear_user_dictionary"), false);

      await clickElement(clearButton);
      await flushUi(2);
      await clickElement(mounted.container.querySelector(".confirm-confirm"));
      await flushUi(4);
      assert.equal(dom.bridge.invokeCalls.some(({ cmd }) => cmd === "settings_clear_user_dictionary"), true);
      assert.equal(mounted.container.querySelector(".confirm-card"), null);
      assert.match(mounted.container.textContent, /用户词典已清空/);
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
    tauri: true,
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
      await flushUi(3);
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
      await flushUi(3);
      assert.ok(warmMounted.container.querySelector(".guide-shell"));
      assert.equal(warmMounted.container.querySelector(".settings-nav"), null);
    } finally {
      await warmMounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
