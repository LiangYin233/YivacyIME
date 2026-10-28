import assert from 'node:assert/strict';
import test from 'node:test';
import { bundleReactComponent, installReactDom } from '../test-support.mjs';
import { unlink, writeFile } from 'node:fs/promises';

test('system extension saves serialize controls and retain the previous extension value', async () => {
  const dom = installReactDom();
  const pending = [];
  globalThis.__APP_VERSION__ = 'test';
  globalThis.systemPageTest = {
    settings: {
      data_dir: 'test',
      log_level: 'warn',
      key_mapping_json: '[]',
      extensions: { emoji_enabled: true, opencc_profile: 'unchanged' },
    },
    engineStatus: null,
    update: (command, args, localApply) => new Promise(resolve => pending.push({
      command,
      args,
      finish: () => {
        const draft = structuredClone(globalThis.systemPageTest.settings);
        localApply(draft);
        globalThis.systemPageTest.settings = draft;
        resolve();
      },
    })),
    resetApplicationData: () => Promise.resolve(),
    showToast: () => {},
  };
  const modulePath = new URL(`./.system-page-test-${process.pid}.mjs`, import.meta.url);
  let root;
  let act;
  try {
    const bundled = await bundleReactComponent({
      entryPoints: ['src/settings/sections/SystemPage.tsx'],
      plugins: [{ name: 'system-page-state', setup(builder) {
        builder.onResolve({ filter: /^\.\.\/store$/ }, () => ({ path: 'store', namespace: 'system-page-test' }));
        builder.onResolve({ filter: /^\.\.\/\.\.\/ipc$/ }, () => ({ path: 'ipc', namespace: 'system-page-test' }));
        builder.onLoad({ filter: /.*/, namespace: 'system-page-test' }, ({ path }) => ({
          contents: path === 'ipc'
            ? 'export const hasTauri=false; export const invokeSettings=()=>Promise.resolve(null);'
            : 'export function useSettings(){return globalThis.systemPageTest;}',
        }));
      }}],
    });
    await writeFile(modulePath, bundled.outputFiles[0].text);
    const react = await import('react');
    act = react.act;
    const { createRoot } = await import('react-dom/client');
    const { SystemPage } = await import(modulePath.href);
    root = createRoot(document.body);
    await act(async () => root.render(react.createElement(SystemPage)));

    const emoji = document.getElementById('emoji-enabled');
    await act(async () => emoji.click());
    assert.equal(pending.length, 1);
    assert.deepEqual({ command: pending[0].command, args: pending[0].args }, {
      command: 'settings_set_extensions',
      args: { extensions: { emoji_enabled: false, opencc_profile: 'unchanged' } },
    });
    const profile = document.getElementById('opencc-profile');
    assert.equal(emoji.disabled, true);
    assert.equal(profile.disabled, true);
    await act(async () => pending.shift().finish());
    assert.equal(emoji.disabled, false);
    assert.equal(profile.disabled, false);

    profile.value = 's2t';
    await act(async () => profile.dispatchEvent(new dom.window.Event('change', { bubbles: true })));
    assert.equal(pending.length, 1);
    assert.deepEqual({ command: pending[0].command, args: pending[0].args }, {
      command: 'settings_set_extensions',
      args: { extensions: { emoji_enabled: false, opencc_profile: 's2t' } },
    });
    assert.equal(emoji.disabled, true);
    assert.equal(profile.disabled, true);
    await act(async () => pending.shift().finish());
    assert.equal(emoji.disabled, false);
    assert.equal(profile.disabled, false);
    assert.equal(profile.querySelector('option[value="s2t"]').textContent, '繁体');

    profile.value = 't2s';
    await act(async () => profile.dispatchEvent(new dom.window.Event('change', { bubbles: true })));
    assert.equal(pending.length, 1);
    assert.deepEqual({ command: pending[0].command, args: pending[0].args }, {
      command: 'settings_set_extensions',
      args: { extensions: { emoji_enabled: false, opencc_profile: 't2s' } },
    });
    assert.equal(profile.querySelector('option[value="t2s"]').textContent, '简体');
    await act(async () => pending.shift().finish());
  } finally {
    if (root) await act(async () => root.unmount());
    await unlink(modulePath).catch(error => { if (error.code !== 'ENOENT') throw error; });
    delete globalThis.systemPageTest;
    delete globalThis.__APP_VERSION__;
    await dom.restore();
  }
});
