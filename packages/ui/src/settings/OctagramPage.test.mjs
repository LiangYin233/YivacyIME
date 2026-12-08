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
  let state = createSampleSettings({
    octagram_model: { id: "import-model-1", name: "日常模型", bytes: 1024, enabled: true },
  });

  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return state;
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_update") {
        const { change } = args;
        if (change.type === "octagram_context") {
          state = { ...state, octagram_context_enabled: change.enabled };
        } else if (change.type === "octagram_model_enabled") {
          state = {
            ...state,
            octagram_model: state.octagram_model
              ? { ...state.octagram_model, enabled: change.enabled }
              : null,
          };
        } else if (change.type === "reranker") {
          state = { ...state, reranker_enabled: change.enabled };
        } else if (change.type === "reranker_context") {
          state = { ...state, reranker_context_enabled: change.enabled };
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

      const contextToggle = mounted.container.querySelector("#reranker-context-toggle");
      assert.ok(contextToggle);
      assert.equal(contextToggle.checked, true);
      assert.equal(contextToggle.disabled, false);

      await clickElement(contextToggle);
      await flushUi(2);

      await clickElement(rerankerToggle);
      await flushUi(2);

      const toggle = mounted.container.querySelector("#octagram-context-toggle");
      assert.ok(toggle);
      assert.equal(toggle.checked, false);
      const contextRows = mounted.container.querySelectorAll(".lm-panel-footer");
      assert.equal(contextRows.length, 2);
      assert.equal(contextToggle.closest(".lm-panel-footer"), contextRows[0]);
      assert.equal(toggle.closest(".lm-panel-footer"), contextRows[1]);

      await clickElement(toggle);
      await flushUi(2);

      const updates = dom.bridge.invokeCalls
        .filter((call) => call.cmd === "settings_update")
        .map((call) => call.args.change);

      assert.deepEqual(updates, [
        { type: "reranker_context", enabled: false },
        { type: "reranker", enabled: false },
        { type: "octagram_context", enabled: true },
      ]);
      assert.equal(rerankerToggle.checked, false);
      assert.equal(toggle.checked, true);
      // The context switch keeps its stored value but is inert without the main switch.
      assert.equal(contextToggle.checked, false);
      assert.equal(contextToggle.disabled, true);

      const modelToggle = mounted.container.querySelector('.octagram-row input[type="checkbox"]');
      assert.ok(modelToggle);
      assert.equal(modelToggle.checked, true);
      assert.match(mounted.container.querySelector(".table-summary").textContent, /已启用/);

      await clickElement(modelToggle);
      await flushUi(2);

      const modelToggleAfter = mounted.container.querySelector('.octagram-row input[type="checkbox"]');
      assert.equal(modelToggleAfter.checked, false);
      assert.match(mounted.container.querySelector(".table-summary").textContent, /已停用/);
      const modelUpdate = dom.bridge.invokeCalls
        .filter((call) => call.cmd === "settings_update")
        .at(-1);
      assert.deepEqual(modelUpdate.args.change, { type: "octagram_model_enabled", enabled: false });
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
