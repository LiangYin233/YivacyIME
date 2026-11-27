import assert from "node:assert/strict";
import test from "node:test";
import {
  clickElement,
  createSampleSettings,
  flushUi,
  installUiDom,
  loadUiModules,
  mountReact,
} from "../test-support.mjs";

test("GuidePage walks step-by-step through welcome, dictionary, octagram, and practice layers", async () => {
  const state = createSampleSettings({
    dictionaries: [{ file: "rime_ice.dict.yaml", name: "rime_ice", rows: 0, stale: false }],
    octagram_models: [{ id: "m1", name: "万象模型", bytes: 1024, enabled: true }],
  });
  const openedLinks = [];
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return structuredClone(state);
      if (cmd === "settings_take_pending_section") return "guide";
      if (cmd === "settings_open_guide_link") {
        openedLinks.push(args.link);
        return null;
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

      // Layer 1 (Welcome): split-pane full-window guide without settings nav.
      assert.equal(mounted.container.querySelector(".settings-nav"), null);
      assert.ok(mounted.container.querySelector(".guide-shell"));
      assert.match(mounted.container.textContent, /欢迎使用 Yivacy IME/);
      assert.equal(mounted.container.querySelector(".guide-practice-input"), null);

      await clickElement(
        Array.from(mounted.container.querySelectorAll("button")).find((btn) => btn.textContent?.includes("开始配置")),
      );
      await flushUi(2);

      // Layer 2 (Dictionary): opens rime_ice / rime_wanxiang and warns on 0-row file.
      assert.match(mounted.container.textContent, /导入纯全拼词库/);
      assert.match(mounted.container.textContent, /检测到 0 词条文件/);
      const dictButtons = Array.from(mounted.container.querySelectorAll(".guide-source-link"));
      assert.equal(dictButtons.length, 2);
      for (const button of dictButtons) {
        await clickElement(button);
      }

      await clickElement(
        Array.from(mounted.container.querySelectorAll(".guide-nav-bar button"))
          .find((btn) => btn.textContent?.includes("跳过此步")),
      );
      await flushUi(2);

      // Layer 3 (Octagram): only Octagram step is mounted and opens rime_wanxiang_data.
      assert.match(mounted.container.textContent, /安装 Octagram 搭配模型/);
      assert.match(mounted.container.textContent, /已启用「万象模型」/);
      await clickElement(mounted.container.querySelector(".guide-source-link"));
      assert.deepEqual(openedLinks, ["rime_ice", "rime_wanxiang", "rime_wanxiang_data"]);

      await clickElement(
        Array.from(mounted.container.querySelectorAll(".guide-nav-bar button"))
          .find((btn) => btn.textContent?.includes("下一步")),
      );
      await flushUi(2);

      // Layer 4 (Practice & Finish): displays input box and finishes into Settings shell.
      const input = mounted.container.querySelector(".guide-practice-input");
      assert.ok(input);
      assert.equal(input.value, "");
      await clickElement(
        Array.from(mounted.container.querySelectorAll(".guide-nav-bar button"))
          .find((btn) => btn.textContent?.includes("完成设置")),
      );
      await flushUi(3);

      assert.equal(mounted.container.querySelector(".guide-shell"), null);
      assert.ok(mounted.container.querySelector(".settings-nav"));
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
