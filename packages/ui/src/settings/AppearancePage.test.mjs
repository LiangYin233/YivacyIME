import assert from 'node:assert/strict';
import test from 'node:test';
import { installReactDom, bundleReactComponent } from '../test-support.mjs';
import { writeFile, unlink } from 'node:fs/promises';

test('candidate page limit previews, saves with appearance, and restores the default', async () => {
  const { window, restore } = installReactDom();
  const pending = [];
  globalThis.appearanceTest = {
    settings: { candidate_ui: { candidates_per_page: 7, theme: 'blue', enter_ms: 0, exit_ms: 200, highlight_ms: 100 } },
    update: (command, args) => new Promise(resolve => pending.push({ command, args, resolve })),
  };
  const modulePath = new URL(`./.appearance-test-${process.pid}.mjs`, import.meta.url);
  let root;
  let act;
  try {
    const bundled = await bundleReactComponent({
      entryPoints: ['src/settings/sections/AppearancePage.tsx'],
      plugins: [{ name: 'settings-state', setup(builder) {
        builder.onResolve({ filter: /^\.\.\/store$/ }, () => ({ path: 'store', namespace: 'appearance-test' }));
        builder.onLoad({ filter: /.*/, namespace: 'appearance-test' }, () => ({
          contents: 'export function useSettings(){return globalThis.appearanceTest;}',
        }));
      }}],
    });
    await writeFile(modulePath, bundled.outputFiles[0].text);
    const react = await import('react');
    act = react.act;
    const { createRoot } = await import('react-dom/client');
    const { AppearancePage } = await import(modulePath.href);
    root = createRoot(document.body);
    const render = () => root.render(react.createElement(AppearancePage));
    await act(async () => render());
    const select = () => document.getElementById('candidates-per-page');
    const save = () => document.querySelector('.appearance-actions button');
    const change = value => {
      select().value = String(value);
      select().dispatchEvent(new window.Event('change', { bubbles: true }));
    };
    assert.equal(select().options.length, 9);
    assert.equal(select().value, '7');
    assert.equal(save().disabled, true);
    await act(async () => change(1));
    assert.equal(document.querySelectorAll('.candidate-row').length, 1);
    assert.equal(document.querySelector('.page-indicator').textContent, '1 / 3');
    assert.equal(pending.length, 0);
    await act(async () => save().click());
    assert.equal(pending[0].command, 'settings_set_candidate_ui');
    assert.deepEqual(pending[0].args.config, { candidates_per_page: 1, theme: 'blue', enter_ms: 0, exit_ms: 200, highlight_ms: 100 });
    assert.equal(document.querySelector('fieldset').disabled, true);
    // A failed save retains the edited limit for retry.
    await act(async () => pending.shift().resolve());
    assert.equal(select().value, '1');
    assert.equal(save().disabled, false);
    await act(async () => change(9));
    await act(async () => save().click());
    const saved = pending.shift();
    assert.equal(saved.args.config.candidates_per_page, 9);
    await act(async () => {
      globalThis.appearanceTest.settings = { candidate_ui: saved.args.config };
      saved.resolve();
      render();
    });
    assert.equal(save().disabled, true);
    await act(async () => document.querySelector('.panel-heading button').click());
    assert.equal(select().value, '7');
    assert.equal(save().disabled, false);
    assert.equal(document.querySelectorAll('.candidate-row').length, 3);
  } finally {
    if (root) await act(async () => root.unmount());
    await unlink(modulePath).catch(error => { if (error.code !== 'ENOENT') throw error; });
    delete globalThis.appearanceTest;
    await restore();
  }
});
