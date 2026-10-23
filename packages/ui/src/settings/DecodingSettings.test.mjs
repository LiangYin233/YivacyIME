import assert from 'node:assert/strict';
import test from 'node:test';
import { build } from 'esbuild';
import { Window } from 'happy-dom';
import { writeFile, unlink } from 'node:fs/promises';

test('score settings save both edits together and retain the draft after a failed save', async () => {
  const window = new Window();
  const previous = new Map();
  for (const name of ['window', 'document', 'navigator', 'HTMLElement', 'Element']) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, value: name === 'window' ? window : window[name] });
  }
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const pending = [];
  globalThis.decodingTest = {
    settings: { user_context_weight_percent: 20, boundary_penalty_units: 32 },
    update: (command, args) => new Promise(resolve => pending.push({ command, args, resolve })),
  };
  const modulePath = new URL(`./.decoding-test-${process.pid}.mjs`, import.meta.url);
  let root;
  let act;
  try {
    const bundled = await build({
      entryPoints: ['src/settings/sections/DecodingSettings.tsx'], bundle: true, write: false,
      format: 'esm', platform: 'node', jsx: 'automatic', packages: 'external',
      plugins: [{ name: 'settings-state', setup(builder) {
        builder.onResolve({ filter: /^\.\.\/store$/ }, () => ({ path: 'store', namespace: 'decoding-test' }));
        builder.onLoad({ filter: /.*/, namespace: 'decoding-test' }, () => ({
          contents: 'export function useSettings(){return globalThis.decodingTest;}',
        }));
      } }],
    });
    await writeFile(modulePath, bundled.outputFiles[0].text);
    const react = await import('react');
    act = react.act;
    const { createRoot } = await import('react-dom/client');
    const { DecodingSettings } = await import(modulePath.href);
    root = createRoot(document.body);
    const render = () => root.render(react.createElement(DecodingSettings));
    await act(async () => render());
    const input = id => document.getElementById(id);
    const button = () => document.querySelector('button');
    const change = (id, value) => {
      const element = input(id);
      Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, 'value').set.call(element, String(value));
      element.dispatchEvent(new window.Event('input', { bubbles: true }));
      element.dispatchEvent(new window.Event('change', { bubbles: true }));
    };
    assert.equal(button().disabled, true);
    await act(async () => {
      globalThis.decodingTest.settings = { user_context_weight_percent: 21, boundary_penalty_units: 33 };
      render();
    });
    assert.equal(input('user-context-weight').value, '21');
    assert.equal(input('boundary-penalty').value, '33');
    assert.equal(button().disabled, true);
    await act(async () => { change('user-context-weight', 30); change('boundary-penalty', 48); });
    assert.equal(pending.length, 0);
    assert.equal(input('user-context-weight').value, '30');
    assert.equal(input('boundary-penalty').value, '48');
    assert.equal(button().disabled, false);
    await act(async () => button().click());
    assert.equal(pending.length, 1);
    assert.equal(pending[0].command, 'settings_set_decode_preferences');
    assert.deepEqual(pending[0].args, { userContextWeightPercent: 30, boundaryPenaltyUnits: 48 });
    assert.equal(document.querySelector('fieldset').disabled, true);
    await act(async () => {
      globalThis.decodingTest.settings = { user_context_weight_percent: 30, boundary_penalty_units: 48 };
      pending.shift().resolve();
      render();
    });
    assert.equal(button().disabled, true);
    await act(async () => change('user-context-weight', 40));
    await act(async () => button().click());
    await act(async () => pending.shift().resolve());
    assert.equal(input('user-context-weight').value, '40');
    assert.equal(input('boundary-penalty').value, '48');
    assert.equal(button().disabled, false);
    assert.match(document.body.textContent, /有未保存的更改/);
    await act(async () => {
      globalThis.decodingTest.settings = { user_context_weight_percent: 22, boundary_penalty_units: 34 };
      render();
    });
    assert.equal(input('user-context-weight').value, '40');
    assert.equal(input('boundary-penalty').value, '48');
  } finally {
    if (root) await act(async () => root.unmount());
    await unlink(modulePath).catch(error => { if (error.code !== 'ENOENT') throw error; });
    delete globalThis.decodingTest;
    delete globalThis.IS_REACT_ACT_ENVIRONMENT;
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else delete globalThis[name];
    }
    await window.happyDOM.close();
  }
});
