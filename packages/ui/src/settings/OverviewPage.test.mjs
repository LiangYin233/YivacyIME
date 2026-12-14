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

test("OverviewPage dispatches typed shortcut, abbreviation, extension, and learning changes", async () => {
  let state = createSampleSettings();

  const dom = installUiDom({
    tauri: true,
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return state;
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_update") {
        const { change } = args;
        if (change.type === "toggle_shortcuts") state = { ...state, toggle_input_shortcuts: change.keys };
        if (change.type === "paging_shortcut") {
          state = {
            ...state,
            paging_shortcuts: change.enabled
              ? [...state.paging_shortcuts, change.id]
              : state.paging_shortcuts.filter((id) => id !== change.id),
          };
        }
        if (change.type === "abbreviation" && change.id === "retroflex") {
          state = { ...state, retroflex_abbreviation: change.enabled };
        }
        if (change.type === "fuzzy_pinyin") state = { ...state, fuzzy_pinyin: change.fuzzy_pinyin };
        if (change.type === "extensions") state = { ...state, extensions: change.extensions };
        if (change.type === "learning") state = { ...state, learning_enabled: change.enabled };
        return state;
      }
      return undefined;
    },
  });

  try {
    const React = await import("react");
    const {
      store: { SettingsProvider },
      page: { OverviewPage },
    } = await loadUiModules({
      store: "src/settings/store.tsx",
      page: "src/settings/sections/OverviewPage.tsx",
    });
    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(OverviewPage)),
    );

    try {
      await flushUi(3);
      assert.equal(mounted.container.querySelector("#candidate-tag-onnx"), null);
      assert.deepEqual(
        Array.from(mounted.container.querySelectorAll(".settings-card h2"), (heading) => heading.textContent),
        ["快捷键", "拼音输入", "个性化与联想", "输出设置"],
      );

      const fuzzyDisclosure = mounted.container.querySelector('[aria-controls="fuzzy-pinyin-options"]');
      const fuzzyOptions = mounted.container.querySelector("#fuzzy-pinyin-options");
      assert.equal(fuzzyDisclosure?.getAttribute("aria-expanded"), "false");
      assert.equal(fuzzyOptions?.hidden, true);
      await clickElement(fuzzyDisclosure);
      assert.equal(fuzzyDisclosure?.getAttribute("aria-expanded"), "true");
      assert.equal(fuzzyOptions?.hidden, false);

      await clickElement(mounted.container.querySelector("#toggle-shortcut-left_shift"));
      await clickElement(mounted.container.querySelector("#paging-shortcut-minus_equals"));
      await clickElement(mounted.container.querySelector("#retroflex-abbreviation"));
      await clickElement(mounted.container.querySelector("#fuzzy-pinyin-zh_z"));
      await clickElement(mounted.container.querySelector("#learning-toggle"));
      await setSelectValue(mounted.container.querySelector("#opencc-profile"), "s2t");

      const updates = dom.bridge.invokeCalls
        .filter((call) => call.cmd === "settings_update")
        .map((call) => call.args.change);

      assert.deepEqual(updates, [
        { type: "toggle_shortcuts", keys: ["right_shift"] },
        { type: "paging_shortcut", id: "minus_equals", enabled: false },
        { type: "abbreviation", id: "retroflex", enabled: false },
        {
          type: "fuzzy_pinyin",
          fuzzy_pinyin: {
            zh_z: true,
            ch_c: false,
            sh_s: false,
            an_ang: false,
            en_eng: false,
            in_ing: false,
            n_l: false,
            f_h: false,
          },
        },
        { type: "learning", enabled: false },
        { type: "extensions", extensions: { emoji_enabled: true, symbol_enabled: true, opencc_profile: "s2t" } },
      ]);
      assert.doesNotMatch(mounted.container.textContent ?? "", /重启引擎后生效/);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
