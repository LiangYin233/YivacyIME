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
      if (cmd === "settings_update") {
        const { change } = args;
        if (change.type === "candidate_tags") {
          state = { ...state, candidate_tags: change.candidate_tags };
        } else {
          state = { ...state, candidate_ui: change.config };
        }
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
      const previewLayout = () => first.container.querySelector(".appearance-preview .candidate-surface").dataset.layout;
      const previewRows = () => first.container.querySelectorAll(".appearance-preview .candidate-list .candidate-row");
      assert.equal(saveBtn().disabled, true);
      assert.equal(previewLayout(), "horizontal");
      assert.equal(first.container.querySelector(".appearance-layout")?.firstElementChild.classList.contains("appearance-preview-panel"), true);
      assert.equal(first.container.querySelector(".appearance-save-mode--instant")?.textContent, "即时生效");

      const pageSize = first.container.querySelector("#candidates-per-page");
      await setSelectValue(pageSize, 9);
      assert.equal(previewRows().length, 9);
      assert.equal(first.container.querySelector(".appearance-preview .page-indicator")?.textContent, "1 / 1");
      await setSelectValue(pageSize, 5);
      assert.equal(previewRows().length, 5);
      assert.equal(first.container.querySelector(".appearance-preview .page-indicator")?.textContent, "1 / 2");
      await clickElement(first.container.querySelector('[aria-label="预览下一页"]'));
      assert.equal(previewRows().length, 4);
      assert.equal(first.container.querySelector(".appearance-preview .page-indicator")?.textContent, "2 / 2");

      await setSelectValue(first.container.querySelector("#candidate-layout"), "vertical");
      assert.equal(previewLayout(), "vertical");
      assert.equal(saveBtn().disabled, false);
      const onnxTag = first.container.querySelector("#candidate-tag-onnx");
      const correctionTag = first.container.querySelector("#candidate-tag-correction");
      await clickElement(onnxTag);
      await clickElement(correctionTag);
      const tagUpdates = dom.bridge.invokeCalls.filter((call) => call.args?.change?.type === "candidate_tags");
      assert.deepEqual(tagUpdates.map((call) => call.args.change.candidate_tags), [
        { gram: true, user: true, onnx: false, correction: true },
        { gram: true, user: true, onnx: false, correction: false },
      ]);
      assert.equal(previewLayout(), "vertical");
      const blueRadio = first.container.querySelector('input[type="radio"][value="blue"]');
      await clickElement(blueRadio);
      const modeSelect = first.container.querySelector("#candidate-color-mode");
      const previewColor = () => first.container.querySelector(".appearance-preview").style.getPropertyValue("--candidate-bg");
      assert.equal(previewColor(), "#FFFFFF");
      await setSelectValue(modeSelect, "dark");
      assert.equal(first.container.querySelector('input[value="dark"]').checked, true);
      await clickElement(first.container.querySelector('input[value="ocean"]'));
      const oceanTheme = CANDIDATE_THEMES.find((theme) => theme.id === "ocean");
      assert.equal(previewColor(), oceanTheme.colors.background);
      await setSelectValue(modeSelect, "light");
      assert.equal(blueRadio.checked, true);
      assert.equal(saveBtn().disabled, false);

      await clickElement(saveBtn());
      const blueTheme = CANDIDATE_THEMES.find((theme) => theme.id === "blue");
      const update = dom.bridge.invokeCalls.find((call) => call.args?.change?.type === "candidate_ui");
      assert.deepEqual(update?.args.change, {
        type: "candidate_ui",
        config: {
          ...state.candidate_ui,
          layout: "vertical",
          colors: blueTheme.colors,
          dark_colors: oceanTheme.colors,
          candidates_per_page: 5,
        },
      });
      assert.equal(saveBtn().disabled, true);
      assert.equal(first.container.querySelector(".appearance-save-status")?.textContent, "所有更改已保存");

      await clickElement(first.container.querySelector(".appearance-settings-panel .panel-heading .text-button"));
      assert.equal(saveBtn().disabled, false);
      assert.equal(previewLayout(), "horizontal");
      await clickElement(first.container.querySelector(".secondary-button"));
      assert.equal(saveBtn().disabled, true);
      assert.equal(previewLayout(), "vertical");

      await clickElement(first.container.querySelector(".appearance-settings-panel .panel-heading .text-button"));
      assert.equal(saveBtn().disabled, false);
      assert.equal(previewLayout(), "horizontal");
      await setSelectValue(modeSelect, "dark");
      assert.equal(first.container.querySelector('input[value="dark"]').checked, true);
      assert.equal(first.container.querySelector(".appearance-save-status")?.textContent, "有未保存的更改");
      await clickElement(saveBtn());
      assert.equal(saveBtn().disabled, true);
      assert.equal(first.container.querySelector(".appearance-save-status")?.textContent, "所有更改已保存");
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
      await setSelectValue(customMount.container.querySelector("#candidate-color-mode"), "dark");
      assert.equal(customMount.container.querySelector(".theme-picker.is-locked"), null);
    } finally {
      await customMount.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
