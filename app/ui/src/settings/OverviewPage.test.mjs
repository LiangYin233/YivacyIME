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
    invokeHandler: async (cmd, args) => {
      if (cmd === "settings_get_state") return state;
      if (cmd === "settings_get_engine_status") return null;
      if (cmd === "settings_update") {
        const { change } = args;
        if (change.type === "runtime") {
          if (change.toggle_shortcuts) state = { ...state, toggle_input_shortcuts: change.toggle_shortcuts };
          if (change.paired_symbols !== undefined) state = { ...state, paired_symbols: change.paired_symbols };
          if (change.paging_shortcut) {
            state = {
              ...state,
              paging_shortcuts: change.paging_shortcut.enabled
                ? [...state.paging_shortcuts, change.paging_shortcut.id]
                : state.paging_shortcuts.filter((id) => id !== change.paging_shortcut.id),
            };
          }
          if (change.extensions) state = { ...state, extensions: change.extensions };
        }
        if (change.type === "engine") {
          if (change.abbreviation) state = { ...state, retroflex_abbreviation: change.abbreviation.enabled };
          if (change.fuzzy_pinyin) state = { ...state, fuzzy_pinyin: change.fuzzy_pinyin };
          if (change.learning_enabled !== undefined) state = { ...state, learning_enabled: change.learning_enabled };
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
      page: { OverviewPage },
    } = await loadUiModules({
      store: "src/settings/store.tsx",
      page: "src/settings/sections/OverviewPage.tsx",
    });
    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(OverviewPage)),
    );
    try {
      await flushUi();
      await clickElement(mounted.container.querySelector("#toggle-shortcut-ctrl"));
      await clickElement(mounted.container.querySelector("#toggle-shortcut-shift"));
      await clickElement(mounted.container.querySelector("#paging-shortcut-brackets"));
      await clickElement(mounted.container.querySelector("#paired-symbols"));
      await clickElement(mounted.container.querySelector("#paging-shortcut-minus_equals"));
      await clickElement(mounted.container.querySelector("#retroflex-abbreviation"));
      await clickElement(mounted.container.querySelector("#fuzzy-pinyin-zh_z"));
      await clickElement(mounted.container.querySelector("#learning-toggle"));
      await setSelectValue(mounted.container.querySelector("#opencc-profile"), "s2t");

      const updates = dom.bridge.invokeCalls
        .filter((call) => call.cmd === "settings_update")
        .map((call) => call.args.change);
      assert.deepEqual(updates, [
        { type: "runtime", toggle_shortcuts: ["shift", "ctrl"] },
        { type: "runtime", toggle_shortcuts: ["ctrl"] },
        { type: "runtime", paging_shortcut: { id: "brackets", enabled: true } },
        { type: "runtime", paired_symbols: true },
        { type: "runtime", paging_shortcut: { id: "minus_equals", enabled: false } },
        { type: "engine", abbreviation: { id: "retroflex", enabled: false } },
        {
          type: "engine",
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
        { type: "engine", learning_enabled: false },
        { type: "runtime", extensions: { emoji_enabled: true, symbol_enabled: true, opencc_profile: "s2t" } },
      ]);
      assert.doesNotMatch(mounted.container.textContent ?? "", /重启引擎后生效/);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});

test("OverviewPage applies toggles optimistically without disabling sibling controls and rolls back on failure", async () => {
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
      page: { OverviewPage },
    } = await loadUiModules({
      store: "src/settings/store.tsx",
      page: "src/settings/sections/OverviewPage.tsx",
    });
    const mounted = await mountReact(
      React.createElement(SettingsProvider, null, React.createElement(OverviewPage)),
    );
    try {
      await flushUi();
      const learning = mounted.container.querySelector("#learning-toggle");
      const paired = mounted.container.querySelector("#paired-symbols");
      const opencc = mounted.container.querySelector("#opencc-profile");
      assert.equal(learning.checked, true);

      await clickElement(learning);
      assert.equal(learning.checked, false);
      assert.equal(learning.disabled, false);
      assert.equal(paired.disabled, false);
      assert.equal(opencc.disabled, false);

      const { act } = React;
      await act(async () => pending.reject(new Error("write failed")));
      await flushUi();
      assert.equal(learning.checked, true);
    } finally {
      await mounted.unmount();
    }
  } finally {
    await dom.cleanup();
  }
});
