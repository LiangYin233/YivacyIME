import assert from 'node:assert/strict';
import test from 'node:test';
import { bundleReactComponent, installReactDom } from '../test-support.mjs';
import { writeFile, unlink } from 'node:fs/promises';

test('engine restart shows the import modal, disables settings, and restores focus on success or failure', async () => {
  const dom = installReactDom();
  const { window } = dom;
  const pending = [];
  globalThis.settingsRestartTest = (command, _args, onError) => {
    if (command === 'settings_get_state') return Promise.resolve({ user_dictionary_counts: null, data_dir: 'test' });
    if (command !== 'settings_restart_engine') return Promise.resolve(null);
    return new Promise(resolve => pending.push(success => {
      if (!success) onError('引擎重启失败');
      resolve(success ? { config_generation: 1 } : null);
    }));
  };
  const modulePath = new URL(`./.settings-app-test-${process.pid}.mjs`, import.meta.url);
  let root;
  let act;
  try {
    const bundled = await bundleReactComponent({
      stdin: {
        contents: 'export { SettingsApp } from "./src/settings/SettingsApp"; export { SettingsProvider } from "./src/settings/store";',
        resolveDir: process.cwd(),
      },
      plugins: [{ name: 'settings-restart', setup(builder) {
        builder.onResolve({ filter: /\/ipc$/ }, () => ({ path: 'ipc', namespace: 'restart-test' }));
        builder.onResolve({ filter: /\.svg\?no-inline$/ }, () => ({ path: 'asset', namespace: 'restart-test' }));
        builder.onLoad({ filter: /.*/, namespace: 'restart-test' }, ({ path }) => ({
          contents: path === 'asset' ? 'export default "logo.svg";' :
            'export const hasTauri = true; export const invokeSettings = (...args) => globalThis.settingsRestartTest(...args);',
        }));
        builder.onResolve({ filter: /^\.\/sections\// }, ({ path }) => ({
          path: path.split('/').pop(), namespace: 'restart-page',
        }));
        builder.onLoad({ filter: /.*/, namespace: 'restart-page' }, ({ path }) => ({
          contents: `export function ${path}() { return null; }`,
        }));
      }}],
    });
    await writeFile(modulePath, bundled.outputFiles[0].text);
    const react = await import('react');
    act = react.act;
    const { createRoot } = await import('react-dom/client');
    const { SettingsApp, SettingsProvider } = await import(modulePath.href);
    root = createRoot(document.body);
    await act(async () => root.render(react.createElement(SettingsProvider, null, react.createElement(SettingsApp))));
    const button = () => document.getElementById('restart-engine');
    const shell = () => document.querySelector('.settings-shell');
    assert.equal(document.querySelector('[role="dialog"]'), null);

    for (const success of [true, false]) {
      button().focus();
      await act(async () => button().click());
      assert.equal(pending.length, 1);
      const modal = document.querySelector('[role="dialog"]');
      assert.ok(modal.classList.contains('dictionary-import-overlay'));
      assert.equal(modal.getAttribute('aria-modal'), 'true');
      assert.equal(modal.getAttribute('aria-labelledby'), 'engine-restart-title');
      assert.match(modal.textContent, /正在重启引擎/);
      assert.equal(document.activeElement, modal);
      assert.equal(shell().hasAttribute('inert'), true);
      assert.equal(shell().getAttribute('aria-busy'), 'true');
      assert.equal(button().disabled, true);
      const escape = new window.KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true });
      modal.dispatchEvent(escape);
      assert.equal(escape.defaultPrevented, true);
      assert.equal(document.querySelector('[role="dialog"]'), modal);
      await act(async () => pending.shift()(success));
      assert.equal(document.querySelector('[role="dialog"]'), null);
      assert.equal(shell().hasAttribute('inert'), false);
      assert.equal(button().disabled, false);
      assert.equal(document.activeElement, button());
      assert.match(document.body.textContent, success ? /引擎已重启/ : /引擎重启失败/);
    }
  } finally {
    if (root) await act(async () => root.unmount());
    await unlink(modulePath).catch(error => { if (error.code !== 'ENOENT') throw error; });
    delete globalThis.settingsRestartTest;
    await dom.restore();
  }
});
