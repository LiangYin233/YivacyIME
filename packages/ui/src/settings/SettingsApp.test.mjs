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
      if (cmd === "settings_get_user_dictionary_counts") return state.user_dictionary_counts;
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
