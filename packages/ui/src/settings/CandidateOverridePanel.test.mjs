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

test("CandidateOverridePanel lists overrides, clears one row, and clears them all", async () => {
  let entries = [
    { code: "nihao", text: "你好", kind: "blocked", weight: 0 },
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
