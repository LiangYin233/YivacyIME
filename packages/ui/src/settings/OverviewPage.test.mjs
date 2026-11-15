import assert from 'node:assert/strict';
import test from 'node:test';
import { installReactDom, mountReactModule, mockModules } from '../test-support.mjs';

test('input preference switches serialize saves, preserve failed values, and surface custom keys', async () => {
  const { window, restore } = installReactDom();
  const pending = [];
  const navigated = [];
  globalThis.overviewTest = {
    settings: {
      extensions: { emoji_enabled: true, opencc_profile: 'unchanged' },
      learning_enabled: true,
      first_letter_abbreviation: true,
      retroflex_abbreviation: true,
      toggle_input_shortcuts: ['left_shift', 'right_shift'],
      custom_toggle_keys: [],
      paging_shortcuts: ['page_up_down'],
    },
    update: (change) => new Promise(resolve => pending.push({ change, resolve })),
    refresh: () => Promise.resolve(),
    refreshEngineStatus: () => Promise.resolve(),
    setActiveSection: (section) => navigated.push(section),
  };
  let fixture;
  try {
    fixture = await mountReactModule({
      entryPoints: ['src/settings/sections/OverviewPage.tsx'],
      plugins: [mockModules([
        [/^\.\.\/store$/, 'export const useSettings = () => globalThis.overviewTest;'],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module: { OverviewPage } } = fixture;
    const render = () => root.render(createElement(OverviewPage));
    await act(async () => render());
    assert.doesNotMatch(document.body.textContent, /已安装词库|永久层|调频层/);
    assert.doesNotMatch(document.body.textContent, /拼音错拼纠正|输入方案全拼/);
    const toggle = id => document.getElementById(`toggle-shortcut-${id}`);
    assert.equal(toggle('left_shift').checked, true);
    assert.equal(toggle('right_shift').checked, true);
    assert.equal(toggle('ctrl_space'), null);
    assert.doesNotMatch(document.body.textContent, /自定义切换键/);

    await act(async () => toggle('left_shift').click());
    assert.equal(pending.length, 1);
    assert.equal(pending[0].change.type, 'toggle_shortcuts');
    assert.deepEqual(pending[0].change, { type: 'toggle_shortcuts', keys: ['right_shift'] });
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
    assert.deepEqual(pending[0].change, { type: 'toggle_shortcuts', keys: [] });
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
    assert.deepEqual(pending[0].change, { type: 'toggle_shortcuts', keys: ['left_shift'] });
    // A failed save leaves the persisted selection available for another attempt.
    await act(async () => pending.shift().resolve());
    assert.equal(document.getElementById('paging-shortcut-page_up_down').checked, true);
    await act(async () => document.getElementById('paging-shortcut-minus_equals').click());
    assert.equal(pending[0].change.type, 'paging_shortcut');
    assert.deepEqual(pending[0].change, { type: 'paging_shortcut', id: 'minus_equals', enabled: true });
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
    assert.equal(pending[0].change.type, 'abbreviation');
    assert.deepEqual(pending[0].change, { type: 'abbreviation', id: 'first_letter', enabled: false });
    assert.equal(document.getElementById('retroflex-abbreviation').disabled, true);
    await act(async () => pending.shift().resolve());
    assert.equal(document.getElementById('first-letter-abbreviation').checked, true);
    await act(async () => document.getElementById('retroflex-abbreviation').click());
    assert.deepEqual(pending[0].change, { type: 'abbreviation', id: 'retroflex', enabled: false });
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
    assert.deepEqual(pending[0].change, { type: 'toggle_shortcuts', keys: ['right_shift'] });
    await act(async () => pending.shift().resolve());

    const finishExtensionSave = async (patch) => {
      const save = pending.shift();
      globalThis.overviewTest.settings = { ...globalThis.overviewTest.settings, ...patch };
      await act(async () => { save.resolve(); render(); });
    };
    const emoji = document.getElementById('emoji-enabled');
    const profile = document.getElementById('opencc-profile');
    assert.ok(profile.parentElement.querySelector('.settings-select-arrow svg'));
    assert.equal(profile.parentElement.querySelector('.settings-select-arrow').getAttribute('aria-hidden'), 'true');
    await act(async () => emoji.click());
    assert.equal(pending.length, 1);
    assert.deepEqual(pending[0].change, {
      type: 'extensions', extensions: { emoji_enabled: false, opencc_profile: 'unchanged' },
    });
    assert.equal(emoji.disabled, true);
    assert.equal(profile.disabled, true);
    await finishExtensionSave({ extensions: { emoji_enabled: false, opencc_profile: 'unchanged' } });
    assert.equal(emoji.disabled, false);
    assert.equal(profile.disabled, false);
    assert.equal(profile.options.length, 19);
    for (const [value, label] of [
      ['s2t', '简体 → 繁体'],
      ['s2twp', '简体 → 台湾正体（含惯用词）'],
      ['t2s', '繁体 → 简体'],
      ['hk2tp', '香港繁体 → 繁体（含惯用词）'],
    ]) {
      profile.value = value;
      await act(async () => profile.dispatchEvent(new window.Event('change', { bubbles: true })));
      assert.equal(pending.length, 1);
      assert.deepEqual(pending[0].change, { type: 'extensions', extensions: { emoji_enabled: false, opencc_profile: value } });
      assert.equal(emoji.disabled, true);
      assert.equal(profile.disabled, true);
      assert.equal(profile.querySelector(`option[value="${value}"]`).textContent, label);
      await finishExtensionSave({ extensions: { emoji_enabled: false, opencc_profile: value } });
      assert.equal(emoji.disabled, false);
      assert.equal(profile.disabled, false);
    }

    const privacyCard = document.querySelector('.privacy-panel');
    assert.ok(privacyCard);
    assert.match(privacyCard.textContent, /完全离线/);
    assert.match(privacyCard.textContent, /零联网通信/);
    assert.match(privacyCard.textContent, /未上屏内容仅存内存/);
    assert.match(privacyCard.textContent, /密码框自动隔离/);
    assert.match(privacyCard.textContent, /本机词频学习已开启/);

    await act(async () => document.getElementById('learning-toggle').click());
    assert.equal(pending.length, 1);
    assert.deepEqual(pending[0].change, { type: 'learning', enabled: false });
    await finishExtensionSave({ learning_enabled: false });
    assert.match(privacyCard.textContent, /本机词频学习已关闭/);

    const buttons = [...privacyCard.querySelectorAll('.privacy-actions button')];
    assert.equal(buttons.length, 2);
    await act(async () => buttons[0].click());
    await act(async () => buttons[1].click());
    assert.deepEqual(navigated, ['user', 'system']);
  } finally {
    if (fixture) await fixture.close();
    delete globalThis.overviewTest;
    await restore();
  }
});
