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

test("OctagramPage dispatches typed octagram and reranker changes", async () => {
  let state = createSampleSettings({
    octagram_model: { id: "import-model-1", name: "日常模型", bytes: 1024, enabled: true },
  });
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return state;
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_update") {
        const { change } = args;
        if (change.type === "engine") {
          state = {
            ...state,
            ...(change.octagram_context_enabled !== undefined
              ? { octagram_context_enabled: change.octagram_context_enabled }
              : {}),
            ...(change.reranker_enabled !== undefined
              ? { reranker_enabled: change.reranker_enabled }
              : {}),
            ...(change.reranker_context_enabled !== undefined
              ? { reranker_context_enabled: change.reranker_context_enabled }
              : {}),
          };
        } else if (change.type === "octagram_model_enabled") {
          state = {
            ...state,
            octagram_model: state.octagram_model && { ...state.octagram_model, enabled: change.enabled },
          };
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
      await flushUi();
      const rerankerToggle = mounted.container.querySelector("#reranker-enabled-toggle");
      const contextToggle = mounted.container.querySelector("#reranker-context-toggle");
      const octagramToggle = mounted.container.querySelector("#octagram-context-toggle");
      assert.equal(rerankerToggle.checked, true);
      assert.equal(contextToggle.checked, true);

      await clickElement(contextToggle);
      await clickElement(rerankerToggle);
      await clickElement(octagramToggle);

      const updates = dom.bridge.invokeCalls
        .filter((call) => call.cmd === "settings_update")
        .map((call) => call.args.change);
      assert.deepEqual(updates, [
        { type: "engine", reranker_context_enabled: false },
        { type: "engine", reranker_enabled: false },
        { type: "engine", octagram_context_enabled: true },
      ]);
      assert.equal(rerankerToggle.checked, false);
      assert.equal(octagramToggle.checked, true);
      assert.equal(contextToggle.checked, false);
      assert.equal(contextToggle.disabled, true);

      const modelToggle = mounted.container.querySelector('.octagram-row input[type="checkbox"]');
      await clickElement(modelToggle);
      assert.equal(modelToggle.checked, false);
      assert.match(mounted.container.querySelector(".table-summary").textContent, /已停用/);
      const lastUpdate = dom.bridge.invokeCalls.filter((call) => call.cmd === "settings_update").at(-1);
      assert.deepEqual(lastUpdate.args.change, { type: "octagram_model_enabled", enabled: false });
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
