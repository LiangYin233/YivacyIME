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

test("CandidateOverridesPage lists overrides, clears one row, and clears them all", async () => {
  let entries = [
    { code: "nihao", text: "你好", kind: "blocked", weight: 0 },
    { code: "zhongguo", text: "中国", kind: "boost", weight: 32768 },
    { code: "beijing", text: "北京", kind: "pinned", weight: 0 },
  ];
  const pageQueries = [];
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
        entries = [];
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
      const navButtons = Array.from(mounted.container.querySelectorAll(".settings-nav .nav-item"));
      await clickElement(navButtons.find((button) => button.textContent?.includes("候选干预")));
      await flushUi(4);

      assert.deepEqual(pageQueries.at(-1), { offset: 0, pageSize: 8 });
      const rows = () => Array.from(mounted.container.querySelectorAll(".user-table-wrap tbody tr"));
      assert.deepEqual(
        rows().map((row) => row.querySelector("td")?.textContent),
        ["屏蔽", "提升排名", "置顶"],
      );
      assert.match(mounted.container.textContent, /3 条/);

      await clickElement(mounted.container.querySelector('button[aria-label="解除 你好 的屏蔽"]'));
      await flushUi(4);
      assert.equal(entries.length, 2);
      assert.deepEqual(
        rows().map((row) => row.querySelector("td")?.textContent),
        ["提升排名", "置顶"],
      );
      assert.match(mounted.container.textContent, /已解除/);

      const clearButton = mounted.container.querySelector("#overrides-clear");
      await clickElement(clearButton);
      await flushUi(2);
      assert.ok(mounted.container.querySelector(".confirm-card"));
      assert.equal(
        dom.bridge.invokeCalls.some(({ cmd }) => cmd === "settings_clear_all_candidate_overrides"),
        false,
      );

      await clickElement(mounted.container.querySelector(".confirm-confirm"));
      await flushUi(4);
      assert.equal(entries.length, 0);
      assert.equal(mounted.container.querySelector(".confirm-card"), null);
      assert.match(mounted.container.textContent, /暂无候选干预/);
      assert.equal(mounted.container.querySelector("#overrides-clear").disabled, true);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
