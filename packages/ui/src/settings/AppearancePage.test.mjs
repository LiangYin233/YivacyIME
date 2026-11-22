import assert from "node:assert/strict";
import test from "node:test";
import {
  clickElement,
  createSampleSettings,
  flushUi,
  installUiDom,
  loadUiModules,
  mountReact,
  setSelectValue,
} from "../test-support.mjs";

test("AppearancePage saves theme/page size changes and locks theme cards for custom colors", async () => {
  let state = createSampleSettings();
  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return structuredClone(state);
      if (cmd === "settings_get_user_dictionary_counts") return state.user_dictionary_counts;
      if (cmd === "settings_update") {
        state = { ...state, candidate_ui: structuredClone(args.change.config) };
        return structuredClone(state);
      }
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const {
      themes: { CANDIDATE_THEMES },
      store: { SettingsProvider },
      page: { AppearancePage },
    } = await loadUiModules({
      themes: "src/themes.ts",
      store: "src/settings/store.tsx",
      page: "src/settings/sections/AppearancePage.tsx",
    });

    // 1. Preset theme + candidates_per_page update.
    const first = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(AppearancePage)),
    );
    try {
      await flushUi(3);
      const saveBtn = () => first.container.querySelector(".primary-button");
      assert.equal(saveBtn().disabled, true);

      const blueRadio = first.container.querySelector('input[type="radio"][value="blue"]');
      await clickElement(blueRadio);
      await setSelectValue(first.container.querySelector("#candidates-per-page"), 5);
      assert.equal(saveBtn().disabled, false);

      await clickElement(saveBtn());
      const blueTheme = CANDIDATE_THEMES.find((theme) => theme.id === "blue");
      const update = dom.bridge.invokeCalls.find((call) => call.cmd === "settings_update");
      assert.deepEqual(update?.args.change, {
        type: "candidate_ui",
        config: {
          ...state.candidate_ui,
          colors: blueTheme.colors,
          candidates_per_page: 5,
        },
      });
      assert.equal(saveBtn().disabled, true);
      assert.equal(first.container.querySelector(".panel-meta")?.textContent, "已保存");

      // Restoring defaults with cloned IPC payload also settles back to saved state.
      await clickElement(first.container.querySelector(".panel-heading .text-button"));
      assert.equal(saveBtn().disabled, false);
      assert.equal(first.container.querySelector(".panel-meta")?.textContent, "有未保存的更改");
      await clickElement(saveBtn());
      assert.equal(saveBtn().disabled, true);
      assert.equal(first.container.querySelector(".panel-meta")?.textContent, "已保存");
    } finally {
      await first.unmount();
    }

    // 2. Custom colors lock the theme picker while keeping defaults reset button functional.
    state = createSampleSettings({
      candidate_ui: {
        ...createSampleSettings().candidate_ui,
        colors: {
          ...createSampleSettings().candidate_ui.colors,
          accent: "#112233",
        },
      },
    });
    const customMount = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(AppearancePage)),
    );
    try {
      await flushUi(3);
      assert.ok(customMount.container.querySelector(".theme-picker.is-locked"));
      assert.match(customMount.container.textContent, /当前使用自定义配色/);
      assert.equal(
        customMount.container.querySelector('input[type="radio"][value="blue"]').disabled,
        true,
      );
      assert.match(customMount.container.textContent, /恢复其他默认项/);
    } finally {
      await customMount.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
