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

test("AppearancePage previews edits, saves palettes, and locks custom colors", async () => {
  let state = createSampleSettings();
  const dom = installUiDom({
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return structuredClone(state);
      if (cmd === "settings_update") {
        const { change } = args;
        state = change.type === "ui"
          ? {
            ...state,
            ...(change.candidate_tags ? { candidate_tags: change.candidate_tags } : {}),
            ...(change.candidate_ui ? { candidate_ui: change.candidate_ui } : {}),
          }
          : state;
        return structuredClone(state);
      }
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const {
      appearance: { CANDIDATE_THEMES },
      store: { SettingsProvider },
      page: { AppearancePage },
    } = await loadUiModules({
      appearance: "src/candidate/appearance.ts",
      store: "src/settings/store.tsx",
      page: "src/settings/sections/AppearancePage.tsx",
    });
    const mountPage = () => mountReact(
      React.createElement(SettingsProvider, null, React.createElement(AppearancePage)),
    );

    const first = await mountPage();
    try {
      await flushUi();
      const saveButton = () => first.container.querySelector(".primary-button");
      const previewLayout = () => first.container.querySelector(".appearance-preview .candidate-surface").dataset.layout;
      const previewRows = () => first.container.querySelectorAll(".appearance-preview .candidate-list .candidate-row");
      assert.equal(saveButton().disabled, true);
      assert.equal(previewLayout(), "horizontal");
      assert.equal(first.container.querySelector(".appearance-save-status")?.textContent, "所有更改已保存");

      const pageSize = first.container.querySelector("#candidates-per-page");
      await setSelectValue(pageSize, 5);
      assert.equal(previewRows().length, 5);
      await clickElement(first.container.querySelector('[aria-label="预览下一页"]'));
      assert.equal(previewRows().length, 4);
      assert.equal(first.container.querySelector(".appearance-preview .page-indicator")?.textContent, "2 / 2");

      await setSelectValue(first.container.querySelector("#candidate-layout"), "vertical");
      assert.equal(previewLayout(), "vertical");
      assert.equal(saveButton().disabled, false);
      assert.equal(first.container.querySelector(".appearance-save-status")?.textContent, "有未保存的更改");

      await clickElement(first.container.querySelector("#candidate-tag-onnx"));
      const tagUpdate = dom.bridge.invokeCalls.find((call) => call.args?.change?.type === "ui" && call.args?.change?.candidate_tags);
      assert.deepEqual(tagUpdate?.args.change.candidate_tags, {
        gram: true,
        user: true,
        onnx: false,
        correction: true,
      });

      const blueRadio = first.container.querySelector('input[type="radio"][value="blue"]');
      await clickElement(blueRadio);
      const modeSelect = first.container.querySelector("#candidate-color-mode");
      const previewColor = () => first.container.querySelector(".appearance-preview").style.getPropertyValue("--candidate-bg");
      assert.equal(previewColor(), "#FFFFFF");
      await setSelectValue(modeSelect, "dark");
      await clickElement(first.container.querySelector('input[value="ocean"]'));
      const oceanTheme = CANDIDATE_THEMES.find((theme) => theme.id === "ocean");
      assert.equal(previewColor(), oceanTheme.colors.background);

      await clickElement(saveButton());
      const blueTheme = CANDIDATE_THEMES.find((theme) => theme.id === "blue");
      const update = dom.bridge.invokeCalls.find((call) => call.args?.change?.type === "ui" && call.args?.change?.candidate_ui);
      assert.deepEqual(update?.args.change, {
        type: "ui",
        candidate_ui: {
          ...state.candidate_ui,
          layout: "vertical",
          colors: blueTheme.colors,
          dark_colors: oceanTheme.colors,
          candidates_per_page: 5,
        },
      });
      assert.equal(saveButton().disabled, true);
      assert.equal(first.container.querySelector(".appearance-save-status")?.textContent, "所有更改已保存");

      await clickElement(first.container.querySelector(".appearance-settings-panel .panel-heading .text-button"));
      assert.equal(saveButton().disabled, false);
      assert.equal(previewLayout(), "horizontal");
      assert.equal(first.container.querySelector(".appearance-save-status")?.textContent, "有未保存的更改");
      await clickElement(first.container.querySelector(".secondary-button"));
      assert.equal(saveButton().disabled, true);
      assert.equal(previewLayout(), "vertical");
    } finally {
      await first.unmount();
    }

    state = createSampleSettings({
      candidate_ui: {
        ...createSampleSettings().candidate_ui,
        colors: { ...createSampleSettings().candidate_ui.colors, accent: "#112233" },
      },
    });
    const custom = await mountPage();
    try {
      await flushUi();
      assert.ok(custom.container.querySelector(".theme-picker.is-locked"));
      assert.match(custom.container.textContent, /当前使用自定义配色/);
      assert.match(custom.container.textContent, /恢复其他默认项/);
      assert.equal(custom.container.querySelector('input[type="radio"][value="blue"]').disabled, true);
      await setSelectValue(custom.container.querySelector("#candidate-color-mode"), "dark");
      assert.equal(custom.container.querySelector(".theme-picker.is-locked"), null);
    } finally {
      await custom.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("AppearancePage toggles candidate tags optimistically without locking the form and keeps draft status during save", async () => {
  const state = createSampleSettings();
  let pending;
  const dom = installUiDom({
    invokeHandler: async (cmd) => {
      if (cmd === "settings_get_state") return structuredClone(state);
      if (cmd === "settings_update") {
        pending = Promise.withResolvers();
        return pending.promise;
      }
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const {
      store: { SettingsProvider },
      page: { AppearancePage },
    } = await loadUiModules({
      store: "src/settings/store.tsx",
      page: "src/settings/sections/AppearancePage.tsx",
    });
    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(AppearancePage)),
    );
    try {
      await flushUi();
      const fieldset = mounted.container.querySelector(".appearance-fields");
      const tag = mounted.container.querySelector("#candidate-tag-onnx");
      const layout = mounted.container.querySelector("#candidate-layout");
      const saveButton = mounted.container.querySelector(".appearance-actions .primary-button");
      const status = mounted.container.querySelector(".appearance-save-status");
      assert.equal(tag.checked, true);

      await clickElement(tag);
      assert.equal(tag.checked, false);
      assert.equal(fieldset.disabled, false);
      assert.equal(layout.disabled, false);

      await React.act(async () => pending.resolve({
        ...state,
        candidate_tags: { ...state.candidate_tags, onnx: false },
      }));
      await flushUi();

      await setSelectValue(layout, "vertical");
      assert.equal(status.textContent, "有未保存的更改");
      await clickElement(saveButton);
      assert.equal(fieldset.disabled, true);
      assert.equal(status.textContent, "有未保存的更改");

      await React.act(async () => pending.reject(new Error("save failed")));
      await flushUi();
      assert.equal(fieldset.disabled, false);
      assert.equal(status.textContent, "有未保存的更改");
      assert.equal(layout.value, "vertical");
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
