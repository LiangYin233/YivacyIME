import assert from 'node:assert/strict';
import test from 'node:test';
import { installReactDom, mountReactModule, mockModules } from '../test-support.mjs';

test('candidate page limit previews, saves with appearance, and restores the default', async () => {
  const { window, restore } = installReactDom();
  const pending = [];
  const blueColors = {
    background: '#FFFFFF', foreground: '#25384F', border: '#B6CCE6',
    accent: '#185AA5', selection: '#E1EEFF', muted: '#61748B',
  };
  globalThis.appearanceTest = {
    settings: { candidate_ui: { candidates_per_page: 7, colors: blueColors, enter_ms: 0, exit_ms: 200, highlight_ms: 100 } },
    update: (change) => new Promise(resolve => pending.push({ change, resolve })),
  };
  let fixture;
  try {
    fixture = await mountReactModule({
      entryPoints: ['src/settings/sections/AppearancePage.tsx'],
      plugins: [mockModules([
        [/^\.\.\/store$/, 'export const useSettings = () => globalThis.appearanceTest;'],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module: { AppearancePage } } = fixture;
    const render = () => root.render(createElement(AppearancePage));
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
    assert.equal(pending[0].change.type, 'candidate_ui');
    assert.deepEqual(pending[0].change.config, { candidates_per_page: 1, colors: blueColors, enter_ms: 0, exit_ms: 200, highlight_ms: 100 });
    assert.equal(document.querySelector('fieldset').disabled, true);
    // A failed save retains the edited limit for retry.
    await act(async () => pending.shift().resolve());
    assert.equal(select().value, '1');
    assert.equal(save().disabled, false);
    await act(async () => change(9));
    await act(async () => save().click());
    const saved = pending.shift();
    assert.equal(saved.change.config.candidates_per_page, 9);
    await act(async () => {
      globalThis.appearanceTest.settings = { candidate_ui: saved.change.config };
      saved.resolve();
      render();
    });
    assert.equal(save().disabled, true);
    await act(async () => document.querySelector('.panel-heading button').click());
    assert.equal(select().value, '7');
    assert.equal(save().disabled, false);
    assert.equal(document.querySelectorAll('.candidate-row').length, 3);
  } finally {
    if (fixture) await fixture.close();
    delete globalThis.appearanceTest;
    await restore();
  }
});
