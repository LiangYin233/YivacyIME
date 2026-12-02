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

test("OctagramPage dispatches typed octagram_context and reranker toggle changes", async () => {
  let state = createSampleSettings({ octagram_context_enabled: true, reranker_enabled: true });

  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return state;
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_update") {
        const { change } = args;
        if (change.type === "octagram_context") {
          state = { ...state, octagram_context_enabled: change.enabled };
        } else if (change.type === "reranker") {
          state = { ...state, reranker_enabled: change.enabled };
        }
        return state;
      }
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const {
      store: { SettingsProvider },
      page: { OctagramPage },
    } = await loadUiModules({
      store: "src/settings/store.tsx",
      page: "src/settings/sections/OctagramPage.tsx",
    });
    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(OctagramPage)),
    );

    try {
      await flushUi(3);
      const rerankerToggle = mounted.container.querySelector("#reranker-enabled-toggle");
      assert.ok(rerankerToggle);
      assert.equal(rerankerToggle.checked, true);

      await clickElement(rerankerToggle);
      await flushUi(2);

      const toggle = mounted.container.querySelector("#octagram-context-toggle");
      assert.ok(toggle);
      assert.equal(toggle.checked, true);

      await clickElement(toggle);
      await flushUi(2);

      const updates = dom.bridge.invokeCalls
        .filter((call) => call.cmd === "settings_update")
        .map((call) => call.args.change);

      assert.deepEqual(updates, [
        { type: "reranker", enabled: false },
        { type: "octagram_context", enabled: false },
      ]);
      assert.equal(rerankerToggle.checked, false);
      assert.equal(toggle.checked, false);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
