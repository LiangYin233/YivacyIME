import assert from 'node:assert/strict';
import test from 'node:test';
import { installReactDom, bundleReactComponent } from '../test-support.mjs';
import { writeFile, unlink } from 'node:fs/promises';

test('input preference switches serialize saves, preserve failed values, and surface custom keys', async () => {
  const { window, restore } = installReactDom();
  const pending = [];
  globalThis.overviewTest = {
    settings: {
      extensions: { emoji_enabled: true, opencc_profile: 'unchanged' },
      learning_enabled: true,
      max_correction_edits: 1,
      first_letter_abbreviation: true,
      retroflex_abbreviation: true,
      dictionaries: [],
      octagram_models: [],
      user_dictionary_counts: { frequency_count: 1, permanent_count: 2 },
      toggle_input_shortcuts: ['left_shift', 'right_shift'],
      custom_toggle_keys: [],
      paging_shortcuts: ['page_up_down'],
    },
    update: (command, args, localApply) => new Promise(resolve => pending.push({ command, args, localApply, resolve })),
    refresh: () => Promise.resolve(),
    refreshEngineStatus: () => Promise.resolve(),
    setActiveSection: () => {},
  };
  const modulePath = new URL(`./.overview-test-${process.pid}.mjs`, import.meta.url);
  let root;
  let act;
  try {
    const bundled = await bundleReactComponent({
      entryPoints: ['src/settings/sections/OverviewPage.tsx'],
      plugins: [{ name: 'settings-state', setup(builder) {
        builder.onResolve({ filter: /^\.\.\/store$/ }, () => ({ path: 'store', namespace: 'overview-test' }));
        builder.onLoad({ filter: /.*/, namespace: 'overview-test' }, () => ({
          contents: 'export function useSettings(){return globalThis.overviewTest;}',
        }));
      }}],
    });
    await writeFile(modulePath, bundled.outputFiles[0].text);
    const react = await import('react');
    act = react.act;
    const { createRoot } = await import('react-dom/client');
    const { OverviewPage } = await import(modulePath.href);
    root = createRoot(document.body);
    const render = () => root.render(react.createElement(OverviewPage));
    await act(async () => render());
    const toggle = id => document.getElementById(`toggle-shortcut-${id}`);
    assert.equal(toggle('left_shift').checked, true);
    assert.equal(toggle('right_shift').checked, true);
    assert.equal(toggle('ctrl_space'), null);
    assert.doesNotMatch(document.body.textContent, /自定义切换键/);

    await act(async () => toggle('left_shift').click());
    assert.equal(pending.length, 1);
    assert.equal(pending[0].command, 'settings_set_toggle_shortcuts');
    assert.deepEqual(pending[0].args, { keys: ['right_shift'] });
    for (const id of ['left_shift', 'right_shift']) {
      assert.equal(toggle(id).disabled, true);
    }
    await act(async () => {
      globalThis.overviewTest.settings = {
        ...globalThis.overviewTest.settings,
        toggle_input_shortcuts: ['right_shift'],
        custom_toggle_keys: ['Ctrl + .', 'F12'],
      };
      pending.shift().resolve();
      render();
    });
    assert.equal(toggle('left_shift').checked, false);
    assert.equal(toggle('left_shift').disabled, false);
    assert.match(document.body.textContent, /自定义切换键/);
    assert.match(document.body.textContent, /Ctrl \+ \.、F12/);

    await act(async () => toggle('right_shift').click());
    assert.equal(pending.length, 1);
    assert.deepEqual(pending[0].args, { keys: [] });
    await act(async () => toggle('left_shift').click());
    assert.equal(pending.length, 1);
    await act(async () => {
      globalThis.overviewTest.settings = {
        ...globalThis.overviewTest.settings,
        toggle_input_shortcuts: [],
      };
      pending.shift().resolve();
      render();
    });
    await act(async () => toggle('left_shift').click());
    assert.deepEqual(pending[0].args, { keys: ['left_shift'] });
    // A failed save leaves the persisted selection available for another attempt.
    await act(async () => pending.shift().resolve());
    assert.equal(document.getElementById('paging-shortcut-page_up_down').checked, true);
    await act(async () => document.getElementById('paging-shortcut-minus_equals').click());
    assert.equal(pending[0].command, 'settings_set_paging_shortcut');
    assert.deepEqual(pending[0].args, { id: 'minus_equals', enabled: true });
    assert.equal(toggle('left_shift').disabled, true);
    await act(async () => document.getElementById('paging-shortcut-page_up_down').click());
    assert.equal(pending.length, 1);
    await act(async () => {
      globalThis.overviewTest.settings = {
        ...globalThis.overviewTest.settings, paging_shortcuts: ['page_up_down', 'minus_equals'],
      };
      pending.shift().resolve();
      render();
    });
    assert.equal(document.getElementById('paging-shortcut-minus_equals').checked, true);
    await act(async () => document.getElementById('first-letter-abbreviation').click());
    assert.equal(pending[0].command, 'settings_set_abbreviation');
    assert.deepEqual(pending[0].args, { id: 'first_letter', enabled: false });
    assert.equal(document.getElementById('retroflex-abbreviation').disabled, true);
    await act(async () => pending.shift().resolve());
    assert.equal(document.getElementById('first-letter-abbreviation').checked, true);
    await act(async () => document.getElementById('retroflex-abbreviation').click());
    assert.deepEqual(pending[0].args, { id: 'retroflex', enabled: false });
    await act(async () => {
      globalThis.overviewTest.settings = { ...globalThis.overviewTest.settings, retroflex_abbreviation: false };
      pending.shift().resolve();
      render();
    });
    assert.equal(document.getElementById('retroflex-abbreviation').checked, false);
    assert.equal(document.getElementById('first-letter-abbreviation').disabled, false);
    assert.equal(toggle('right_shift').checked, false);
    assert.equal(toggle('right_shift').disabled, false);
    await act(async () => toggle('right_shift').click());
    assert.deepEqual(pending[0].args, { keys: ['right_shift'] });
    await act(async () => pending.shift().resolve());

    const finishExtensionSave = async () => {
      const save = pending.shift();
      const draft = structuredClone(globalThis.overviewTest.settings);
      save.localApply(draft);
      globalThis.overviewTest.settings = draft;
      await act(async () => { save.resolve(); render(); });
    };
    const emoji = document.getElementById('emoji-enabled');
    const profile = document.getElementById('opencc-profile');
    await act(async () => emoji.click());
    assert.equal(pending.length, 1);
    assert.deepEqual({ command: pending[0].command, args: pending[0].args }, {
      command: 'settings_set_extensions',
      args: { extensions: { emoji_enabled: false, opencc_profile: 'unchanged' } },
    });
    assert.equal(emoji.disabled, true);
    assert.equal(profile.disabled, true);
    await finishExtensionSave();
    assert.equal(emoji.disabled, false);
    assert.equal(profile.disabled, false);
    for (const [value, label] of [['s2t', '繁体'], ['t2s', '简体']]) {
      profile.value = value;
      await act(async () => profile.dispatchEvent(new window.Event('change', { bubbles: true })));
      assert.equal(pending.length, 1);
      assert.deepEqual(pending[0].args, { extensions: { emoji_enabled: false, opencc_profile: value } });
      assert.equal(emoji.disabled, true);
      assert.equal(profile.disabled, true);
      assert.equal(profile.querySelector(`option[value="${value}"]`).textContent, label);
      await finishExtensionSave();
      assert.equal(emoji.disabled, false);
      assert.equal(profile.disabled, false);
    }
  } finally {
    if (root) await act(async () => root.unmount());
    await unlink(modulePath).catch(error => { if (error.code !== 'ENOENT') throw error; });
    delete globalThis.overviewTest;
    await restore();
  }
});
