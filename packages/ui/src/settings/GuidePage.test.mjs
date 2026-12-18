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

test("GuidePage walks welcome, dictionary, octagram, and completion layers", async () => {
  const state = createSampleSettings({
    dictionaries: [{ file: "rime_ice.dict.yaml", name: "rime_ice", rows: 0, stale: false }],
    octagram_model: { id: "m1", name: "万象模型", bytes: 1024, enabled: true },
  });
  const openedLinks = [];
  const dom = installUiDom({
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
      const button = (label) =>
        Array.from(mounted.container.querySelectorAll("button"))
          .find((candidate) => candidate.textContent?.includes(label));
      assert.equal(mounted.container.querySelector(".settings-nav"), null);
      assert.match(mounted.container.textContent, /欢迎使用 Yivacy IME/);

      await clickElement(button("开始配置"));
      assert.match(mounted.container.textContent, /导入纯全拼词库/);
      assert.match(mounted.container.textContent, /检测到 0 词条文件/);
      for (const link of mounted.container.querySelectorAll(".guide-source-link")) {
        await clickElement(link);
      }
      await clickElement(button("跳过此步"));

      assert.match(mounted.container.textContent, /安装 Octagram 搭配模型/);
      assert.match(mounted.container.textContent, /已启用「万象模型」/);
      await clickElement(mounted.container.querySelector(".guide-source-link"));
      await clickElement(button("下一步"));

      assert.match(mounted.container.textContent, /配置完成，欢迎使用字在/);
      await clickElement(button("完成设置"));
      assert.equal(mounted.container.querySelector(".guide-shell"), null);
      assert.ok(mounted.container.querySelector(".settings-nav"));
      assert.deepEqual(openedLinks, ["rime_ice", "rime_wanxiang", "rime_wanxiang_data"]);

      await act(async () => dom.bridge.emit("settings-navigate", "guide"));
      await flushUi();
      assert.ok(mounted.container.querySelector(".guide-shell"));
      assert.equal(mounted.container.querySelector(".settings-nav"), null);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
