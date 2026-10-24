import assert from 'node:assert/strict';
import test from 'node:test';
import { build } from 'esbuild';
import { Window } from 'happy-dom';
import { writeFile, unlink } from 'node:fs/promises';

test('toggle shortcut switches serialize saves and surface custom keys', async () => {
  const window = new Window();
  const previous = new Map();
  for (const name of ['window', 'document', 'navigator', 'HTMLElement', 'Element']) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, value: name === 'window' ? window : window[name] });
  }
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const pending = [];
  globalThis.overviewTest = {
    settings: {
      learning_enabled: true,
      max_correction_edits: 1,
      user_context_weight_percent: 20,
      boundary_penalty_units: 32,
      dictionaries: [],
      octagram_models: [],
      user_dictionary_counts: { frequency_count: 1, permanent_count: 2 },
      toggle_input_shortcuts: ['left_shift', 'right_shift'],
      custom_toggle_keys: [],
    },
    engineStatus: null,
    update: (command, args) => new Promise(resolve => pending.push({ command, args, resolve })),
    refresh: () => Promise.resolve(),
    refreshEngineStatus: () => Promise.resolve(),
    setActiveSection: () => {},
  };
  const modulePath = new URL(`./.overview-test-${process.pid}.mjs`, import.meta.url);
  let root;
  let act;
  try {
    const bundled = await build({
      entryPoints: ['src/settings/sections/OverviewPage.tsx'], bundle: true, write: false,
      format: 'esm', platform: 'node', jsx: 'automatic', packages: 'external',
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
    assert.equal(toggle('ctrl_space').checked, false);
    assert.doesNotMatch(document.body.textContent, /自定义切换键/);

    await act(async () => toggle('ctrl_space').click());
    assert.equal(pending.length, 1);
    assert.equal(pending[0].command, 'settings_set_toggle_shortcuts');
    assert.deepEqual(pending[0].args, { keys: ['left_shift', 'right_shift', 'ctrl_space'] });
    for (const id of ['left_shift', 'right_shift', 'ctrl_space']) {
      assert.equal(toggle(id).disabled, true);
    }
    await act(async () => {
      globalThis.overviewTest.settings = {
        ...globalThis.overviewTest.settings,
        toggle_input_shortcuts: ['left_shift', 'right_shift', 'ctrl_space'],
        custom_toggle_keys: ['Ctrl + .', 'F12'],
      };
      pending.shift().resolve();
      render();
    });
    assert.equal(toggle('ctrl_space').checked, true);
    assert.equal(toggle('left_shift').disabled, false);
    assert.match(document.body.textContent, /自定义切换键/);
    assert.match(document.body.textContent, /Ctrl \+ \.、F12/);

    await act(async () => toggle('left_shift').click());
    assert.equal(pending.length, 1);
    assert.deepEqual(pending[0].args, { keys: ['right_shift', 'ctrl_space'] });
    await act(async () => toggle('right_shift').click());
    assert.equal(pending.length, 1);
    await act(async () => {
      globalThis.overviewTest.settings = {
        ...globalThis.overviewTest.settings,
        toggle_input_shortcuts: ['right_shift', 'ctrl_space'],
      };
      pending.shift().resolve();
      render();
    });
    await act(async () => toggle('right_shift').click());
    assert.deepEqual(pending[0].args, { keys: ['ctrl_space'] });
    // A failed save leaves the persisted selection available for another attempt.
    await act(async () => pending.shift().resolve());
    assert.equal(toggle('right_shift').checked, true);
    assert.equal(toggle('right_shift').disabled, false);
    await act(async () => toggle('right_shift').click());
    assert.deepEqual(pending[0].args, { keys: ['ctrl_space'] });
    await act(async () => pending.shift().resolve());
  } finally {
    if (root) await act(async () => root.unmount());
    await unlink(modulePath).catch(error => { if (error.code !== 'ENOENT') throw error; });
    delete globalThis.overviewTest;
    delete globalThis.IS_REACT_ACT_ENVIRONMENT;
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else delete globalThis[name];
    }
    await window.happyDOM.close();
  }
});
