import assert from 'node:assert/strict';
import test from 'node:test';
import { installReactDom, mountReactModule, loadTestModule, mockModules } from '../test-support.mjs';
import * as keys from '../keyCodes.ts';

test('resource imports show busy dialogs and restore focus after completion', async () => {
  for (const [component, title, kind, path] of [
    ['DictionariesPage', '正在导入词库', 'import_dictionary', 'C:/词库.dict.yaml'],
    ['OctagramPage', '正在导入 Octagram 模型', 'import_octagram_model', 'C:/模型.gram'],
  ]) {
    const dom = installReactDom();
    const pending = [];
    const errors = [];
    let selected = path;
    globalThis.resourceImportTest = {
      settings: { dictionaries: [], octagram_models: [] },
      update: (change) => new Promise(resolve => pending.push({ change, resolve })),
      showToast: message => errors.push(message),
      open: async () => {
        if (selected instanceof Error) throw selected;
        return selected;
      },
    };
    let fixture;
    try {
      fixture = await mountReactModule({
        entryPoints: [`src/settings/sections/${component}.tsx`],
        plugins: [mockModules([
          [/^\.\.\/store$/, 'export const useSettings = () => globalThis.resourceImportTest;'],
          [/^@tauri-apps\/plugin-dialog$/, 'export const open = (...args) => globalThis.resourceImportTest.open(...args);'],
          [/\/ipc$/, 'export const hasTauri = true;'],
        ])],
      }, import.meta.url);
      const { root, act, createElement, module } = fixture;
      await act(async () => root.render(createElement(module[component])));
      const button = document.querySelector('.file-picker-button');
      button.focus();
      await act(async () => button.click());
      assert.deepEqual(pending.map(({ change }) => change), [{ type: kind, path }]);
      const dialog = document.querySelector('[role="dialog"]');
      assert.match(dialog.textContent, new RegExp(title));
      assert.equal(document.activeElement, dialog);
      assert.equal(button.disabled, true);
      await act(async () => pending.shift().resolve());
      await act(async () => new Promise(resolve => setTimeout(resolve, 0)));
      assert.equal(document.querySelector('[role="dialog"]'), null);
      assert.equal(document.activeElement, button);
      selected = null;
      await act(async () => button.click());
      assert.equal(pending.length, 0);
      selected = new Error('选择失败');
      await act(async () => button.click());
      assert.match(errors.at(-1), /选择失败/);
    } finally {
      if (fixture) await fixture.close();
      delete globalThis.resourceImportTest;
      await dom.restore();
    }
  }
});

test('key mappings show sided modifiers and US key labels from shared constants', async () => {
  const { KeyMappingsView } = await loadTestModule({ entryPoints: ['src/settings/components/KeyMappingsView.tsx'] }, import.meta.url);
  const { createElement } = await import('react');
  const { renderToStaticMarkup } = await import('react-dom/server');
  const mappings = [
    keys.VK_LSHIFT, keys.VK_RSHIFT, keys.VK_LCONTROL, keys.VK_RCONTROL,
    keys.VK_LMENU, keys.VK_RMENU, keys.VK_SNAPSHOT, keys.VK_OEM_7, keys.VK_OEM_5,
    keys.VK_A, keys.VK_0, keys.VK_F1, keys.VK_F24,
  ].map(virtual_key => ({
    key: { virtual_key, modifiers: 0, input_mode: 'chinese' },
    trigger: 'down', output: { type: 'pass_through' },
  }));
  mappings.push({
    key: { virtual_key: keys.VK_SPACE, modifiers: Object.values(keys.KEY_MODIFIERS).reduce((all, bit) => all | bit, 0) },
    trigger: 'down', output: { type: 'commit' },
  });
  const html = renderToStaticMarkup(createElement(KeyMappingsView, { mappings }));
  assert.deepEqual([...html.matchAll(/<kbd>(.*?)<\/kbd>/g)].map(([, label]) => label), [
    '左 Shift', '右 Shift', '左 Ctrl', '右 Ctrl', '左 Alt', '右 Alt', 'Print Screen', '&#x27;', '\\',
    'A', '0', 'F1', 'F24', 'Ctrl', 'Alt', 'Shift', 'Win', 'Space',
  ]);
});

test('user dictionary actions refresh counts and pages without loading resource catalogs', async () => {
  const dom = installReactDom();
  dom.window.confirm = () => true;
  const dictionaries = [{ file: 'sample.dict.yaml' }];
  const models = [{ id: 'model-1' }];
  let rows = Array.from({ length: 9 }, (_, index) => ({ code: `p${index}`, text: `词条${index}`, frequency: 1 }));
  let available = true;
  let mutationSucceeds = true;
  const commands = [];
  globalThis.userDictionaryTest = async (command, args) => {
    commands.push([command, args]);
    switch (command) {
      case 'settings_get_state': return { data_dir: 'test', dictionaries, octagram_models: models };
      case 'settings_get_user_dictionary_counts': return available ? { permanent_count: rows.length, frequency_count: 0 } : null;
      case 'settings_get_user_dictionary_page': {
        const entries = args.layer === 'permanent' ? rows : [];
        return { layer: args.layer, offset: args.offset, total_count: entries.length, entries: entries.slice(args.offset, args.offset + args.pageSize) };
      }
      case 'settings_delete_user_entry':
        if (mutationSucceeds) rows = rows.filter(row => row.code !== args.code);
        return mutationSucceeds;
      case 'settings_clear_user_dictionary':
        if (mutationSucceeds) rows = [];
        return mutationSucceeds;
      case 'settings_restart_engine': return {};
      case 'settings_get_engine_status': return {};
      default: assert.fail(command);
    }
  };
  let fixture;
  try {
    fixture = await mountReactModule({
      stdin: {
        contents: 'import { UserPage } from "./src/settings/sections/UserPage"; export { SettingsProvider } from "./src/settings/store"; import { useSettings } from "./src/settings/store"; import { createElement } from "react"; export function Probe() { const view = useSettings(); globalThis.userDictionaryView = view; return view.activeSection === "user" ? createElement(UserPage) : null; }',
        resolveDir: process.cwd(),
      },
      plugins: [mockModules([
        [/\/ipc$/, 'export const hasTauri = true; export const invokeSettings = (...args) => globalThis.userDictionaryTest(...args);'],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module: { SettingsProvider, Probe } } = fixture;
    await act(async () => root.render(createElement(SettingsProvider, null, createElement(Probe))));
    const current = () => globalThis.userDictionaryView;
    assert.deepEqual(commands.map(([command]) => command), ['settings_get_state']);

    commands.length = 0;
    await act(async () => current().setActiveSection('user'));
    assert.deepEqual(commands.map(([command]) => command), [
      'settings_get_user_dictionary_counts', 'settings_get_user_dictionary_page', 'settings_get_user_dictionary_page',
    ]);
    assert.equal(current().settings.dictionaries, dictionaries);
    assert.equal(current().settings.octagram_models, models);
    const permanentTable = () => document.querySelector('table[aria-label="用户词典记忆词条"]');
    await act(async () => document.querySelector('[aria-label="下一页：用户词典记忆"]').click());
    assert.match(permanentTable().textContent, /词条8/);

    mutationSucceeds = false;
    commands.length = 0;
    await act(async () => document.querySelector('[aria-label="删除用户词典记忆词条 词条8"]').click());
    assert.deepEqual(commands.map(([command]) => command), ['settings_delete_user_entry']);
    assert.match(permanentTable().textContent, /词条8/);
    await act(async () => current().clearUserDictionary());
    assert.equal(current().settings.user_dictionary_counts.permanent_count, 9);

    mutationSucceeds = true;
    commands.length = 0;
    await act(async () => document.querySelector('[aria-label="删除用户词典记忆词条 词条8"]').click());
    assert.equal(current().settings.user_dictionary_counts.permanent_count, 8);
    assert.match(permanentTable().textContent, /词条0/);
    assert.doesNotMatch(permanentTable().textContent, /词条8/);
    assert.ok(commands.some(([command, args]) => command === 'settings_get_user_dictionary_page' && args.layer === 'permanent' && args.offset === 0));
    assert.ok(commands.every(([command]) => command !== 'settings_get_state'));

    commands.length = 0;
    await act(async () => current().clearUserDictionary());
    assert.match(permanentTable().textContent, /暂无永久词条/);
    assert.equal(current().settings.user_dictionary_counts.permanent_count, 0);
    assert.ok(commands.every(([command]) => command !== 'settings_get_state'));

    available = false;
    await act(async () => current().refreshUserDictionaryCounts());
    assert.match(document.body.textContent, /引擎服务不可用/);
    available = true;
    rows = [{ code: 'ni', text: '你' }];
    commands.length = 0;
    await act(async () => [...document.querySelectorAll('button')].find(button => button.textContent === '重新连接').click());
    assert.equal(current().settings.user_dictionary_counts.permanent_count, 1);
    assert.ok(commands.every(([command]) => command !== 'settings_get_state'));

    // A restart must reload pages even when the new database has the same counts.
    rows = [{ code: 'hao', text: '好' }];
    await act(async () => current().restartEngine());
    assert.match(permanentTable().textContent, /好/);
    assert.doesNotMatch(permanentTable().textContent, /你/);

    await act(async () => current().setActiveSection('overview'));
    commands.length = 0;
    await act(async () => current().restartEngine());
    assert.equal(current().settings.user_dictionary_counts, null);
    assert.ok(commands.every(([command]) => command !== 'settings_get_user_dictionary_counts'));
  } finally {
    if (fixture) await fixture.close();
    delete globalThis.userDictionaryTest;
    delete globalThis.userDictionaryView;
    await dom.restore();
  }
});

test('concurrent settings saves reach the backend in submission order', async () => {
  const dom = installReactDom();
  const initial = { data_dir: 'test', log_level: 'warn' };
  const saves = [];
  globalThis.settingsSaveTest = (command, args) => {
    if (command === 'settings_get_state') return Promise.resolve(initial);
    assert.equal(command, 'settings_update');
    return new Promise((resolve) => saves.push({ value: args.change.level, resolve }));
  };
  let fixture;
  try {
    fixture = await mountReactModule({
      stdin: {
        contents: 'export { SettingsProvider } from "./src/settings/store"; import { useSettings } from "./src/settings/store"; export function SettingsProbe() { globalThis.settingsSaveView = useSettings(); return null; }',
        resolveDir: process.cwd(),
      },
      plugins: [mockModules([
        [/\/ipc$/, 'export const hasTauri = true; export const invokeSettings = (...args) => globalThis.settingsSaveTest(...args);'],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module: { SettingsProvider, SettingsProbe } } = fixture;
    await act(async () => root.render(createElement(SettingsProvider, null, createElement(SettingsProbe))));
    const save = (level) => globalThis.settingsSaveView.update({ type: 'log_level', level });

    let first;
    let second;
    await act(async () => {
      first = save('info');
      second = save('debug');
    });
    assert.deepEqual(saves.map(({ value }) => value), ['info']);
    await act(async () => {
      saves[0].resolve({ log_level: 'info' });
      await first;
    });
    assert.deepEqual(saves.map(({ value }) => value), ['info', 'debug']);
    await act(async () => {
      saves[1].resolve({ log_level: 'debug' });
      await second;
    });
    assert.equal(globalThis.settingsSaveView.settings.log_level, 'debug');
  } finally {
    if (fixture) await fixture.close();
    delete globalThis.settingsSaveTest;
    delete globalThis.settingsSaveView;
    await dom.restore();
  }
});

test('settings and user counts refresh independently and preserve other state', async () => {
  const dom = installReactDom();
  const dictionaries = [{ file: 'sample.dict.yaml' }];
  const models = [{ id: 'import-2' }];
  const counts = { frequency_count: 3, permanent_count: 5 };
  let state = { data_dir: 'test', learning_enabled: true, dictionaries, octagram_models: models };
  let response;
  const commands = [];
  globalThis.settingsPatchTest = (command) => {
    commands.push(command);
    return Promise.resolve(command === 'settings_get_state' ? state : response);
  };
  let fixture;
  try {
    fixture = await mountReactModule({
      stdin: {
        contents: 'export { SettingsProvider } from "./src/settings/store"; import { useSettings } from "./src/settings/store"; export function SettingsProbe() { globalThis.settingsPatchView = useSettings(); return null; }',
        resolveDir: process.cwd(),
      },
      plugins: [mockModules([
        [/\/ipc$/, 'export const hasTauri = true; export const invokeSettings = (...args) => globalThis.settingsPatchTest(...args);'],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module: { SettingsProvider, SettingsProbe } } = fixture;
    await act(async () => root.render(createElement(SettingsProvider, null, createElement(SettingsProbe))));
    const current = () => globalThis.settingsPatchView;
    const save = () => current().update({ type: 'learning', enabled: false });

    assert.deepEqual(commands, ['settings_get_state']);
    assert.equal(current().settings.user_dictionary_counts, null);
    response = counts;
    await act(async () => current().refreshUserDictionaryCounts());
    assert.equal(commands.at(-1), 'settings_get_user_dictionary_counts');
    assert.equal(current().settings.user_dictionary_counts, counts);
    response = undefined;
    await act(async () => current().refreshUserDictionaryCounts());
    assert.equal(current().settings.user_dictionary_counts, counts);

    const engineStatus = { engine_version: 'test' };
    response = engineStatus;
    await act(async () => current().refreshEngineStatus());
    assert.equal(current().engineStatus, engineStatus);
    response = undefined;
    await act(async () => current().refreshEngineStatus());
    assert.equal(current().engineStatus, engineStatus);
    response = null;
    await act(async () => current().refreshEngineStatus());
    assert.equal(current().engineStatus, null);

    response = { learning_enabled: false };
    await act(async () => save());
    assert.equal(commands.at(-1), 'settings_update');
    assert.equal(current().settings.learning_enabled, false);
    assert.equal(current().settings.dictionaries, dictionaries);
    assert.equal(current().settings.octagram_models, models);
    assert.equal(current().settings.user_dictionary_counts, counts);

    response = { dictionaries: [], octagram_models: [] };
    await act(async () => current().update({ type: 'remove_dictionary', file: 'sample.dict.yaml' }));
    assert.deepEqual(current().settings.dictionaries, []);
    assert.deepEqual(current().settings.octagram_models, []);
    assert.equal(current().settings.learning_enabled, false);
    assert.equal(current().settings.user_dictionary_counts, counts);

    response = null;
    await act(async () => save());
    assert.equal(current().settings.learning_enabled, false);
    assert.equal(current().settings.user_dictionary_counts, counts);

    state = { data_dir: 'test', learning_enabled: true, dictionaries, octagram_models: models };
    await act(async () => current().refresh());
    assert.equal(current().settings.learning_enabled, true);
    assert.equal(current().settings.user_dictionary_counts, counts);
    response = null;
    await act(async () => current().refreshUserDictionaryCounts());
    assert.equal(current().settings.user_dictionary_counts, null);
    assert.equal(current().settings.dictionaries, dictionaries);
    assert.equal(current().settings.octagram_models, models);
  } finally {
    if (fixture) await fixture.close();
    delete globalThis.settingsPatchTest;
    delete globalThis.settingsPatchView;
    await dom.restore();
  }
});

test('engine restart shows the import modal, disables settings, and restores focus on success or failure', async () => {
  const dom = installReactDom();
  const { window } = dom;
  const pending = [];
  globalThis.settingsRestartTest = (command, _args, onError) => {
    if (command === 'settings_get_state') return Promise.resolve({ data_dir: 'test' });
    if (command !== 'settings_restart_engine') return Promise.resolve(null);
    return new Promise(resolve => pending.push(success => {
      if (!success) onError('引擎重启失败');
      resolve(success ? {} : null);
    }));
  };
  let fixture;
  try {
    fixture = await mountReactModule({
      stdin: {
        contents: 'export { SettingsApp } from "./src/settings/SettingsApp"; export { SettingsProvider } from "./src/settings/store";',
        resolveDir: process.cwd(),
      },
      plugins: [mockModules([
        [/\/ipc$/, 'export const hasTauri = true; export const invokeSettings = (...args) => globalThis.settingsRestartTest(...args);'],
        [/\.svg\?no-inline$/, 'export default "logo.svg";'],
        [/^\.\/sections\//, path => `export function ${path.split('/').pop()}() { return null; }`],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module: { SettingsApp, SettingsProvider } } = fixture;
    await act(async () => root.render(createElement(SettingsProvider, null, createElement(SettingsApp))));
    assert.equal(document.querySelector('.settings-nav .nav-count'), null);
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
      assert.equal(modal.getAttribute('aria-labelledby'), 'settings-blocking-title');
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
    if (fixture) await fixture.close();
    delete globalThis.settingsRestartTest;
    await dom.restore();
  }
});


test('configuration recovery stays usable while settings fail and repairs files separately', async () => {
  const dom = installReactDom();
  dom.window.confirm = () => true;
  const commands = [];
  let issues = [
    { file: 'runtime', name: 'config.json', kind: 'Parse', location: '行 1，列 3' },
    { file: 'engine', name: 'engine.json', kind: 'InvalidConfig', location: 'decoder.beam_width' },
    { file: 'ui', name: 'ui.json', kind: 'Parse', location: '行 1，列 1' },
  ];
  globalThis.settingsRecoveryTest = async (command, args, onError) => {
    commands.push([command, args]);
    if (command === 'settings_get_state') {
      if (issues.length) { onError('配置读取失败'); return null; }
      return { data_dir: 'test' };
    }
    if (command === 'settings_get_recovery_state') return issues;
    if (command === 'settings_restore_config') {
      issues = issues.filter(issue => issue.file !== args.file);
      return { backup_path: `${args.file}.bak`, engine_applied: issues.length === 0 };
    }
    if (command === 'settings_open_data_directory') return true;
    assert.fail(command);
  };
  let fixture;
  try {
    fixture = await mountReactModule({
      entryPoints: ['src/settings/store.tsx'],
      plugins: [mockModules([
        [/\/ipc$/, 'export const hasTauri = true; export const invokeSettings = (...args) => globalThis.settingsRecoveryTest(...args);'],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module: { SettingsProvider } } = fixture;
    await act(async () => root.render(createElement(SettingsProvider, null, createElement('p', null, '正常设置'))));
    assert.match(document.body.textContent, /恢复设置/);
    assert.match(document.body.textContent, /config.json/);
    assert.match(document.body.textContent, /decoder.beam_width/);
    const button = label => [...document.querySelectorAll('button')].find(button => button.textContent === label);
    await act(async () => button('打开数据目录').click());
    assert.ok(commands.some(([command]) => command === 'settings_open_data_directory'));
    await act(async () => button('重新读取').click());
    await act(async () => button('备份并恢复此文件').click());
    assert.match(document.body.textContent, /engine.json/);
    assert.equal(document.querySelectorAll('article').length, 2);
    const uiIssue = [...document.querySelectorAll('article')].find(article => article.querySelector('h2').textContent === 'ui.json');
    await act(async () => uiIssue.querySelector('button').click());
    assert.equal(document.querySelectorAll('article').length, 1);
    assert.match(document.body.textContent, /已恢复 ui.json/);
    assert.doesNotMatch(document.body.textContent, /重启引擎/);
    await act(async () => button('备份并恢复此文件').click());
    assert.match(document.body.textContent, /正常设置/);
    assert.deepEqual(commands.filter(([command]) => command === 'settings_restore_config').map(([, args]) => args.file), ['runtime', 'ui', 'engine']);
  } finally {
    if (fixture) await fixture.close();
    delete globalThis.settingsRecoveryTest;
    await dom.restore();
  }
});

test('dictionaries page allows removing the last dictionary and renders an empty state', async () => {
  const dom = installReactDom();
  globalThis.dictionaryRemoveTest = {
    settings: {
      dictionaries: [{ file: 'yivacyime.dict.yaml', name: 'yivacyime', rows: 1_066_723, stale: false }],
    },
    update: async () => {},
    showToast: () => {},
  };
  let fixture;
  try {
    fixture = await mountReactModule({
      entryPoints: ['src/settings/sections/DictionariesPage.tsx'],
      plugins: [mockModules([
        [/^\.\.\/store$/, 'export const useSettings = () => globalThis.dictionaryRemoveTest;'],
        [/^@tauri-apps\/plugin-dialog$/, 'export const open = async () => null;'],
        [/\/ipc$/, 'export const hasTauri = true;'],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module } = fixture;
    await act(async () => root.render(createElement(module.DictionariesPage)));
    assert.equal(document.querySelector('[aria-label="移除词库 yivacyime"]').disabled, false);

    globalThis.dictionaryRemoveTest = {
      ...globalThis.dictionaryRemoveTest,
      settings: { dictionaries: [] },
    };
    await act(async () => root.render(createElement(module.DictionariesPage)));
    assert.equal(document.querySelector('[aria-label="重新生成词库缓存"]').disabled, false);
    assert.match(document.body.textContent, /还没有词库文件/);
  } finally {
    if (fixture) await fixture.close();
    delete globalThis.dictionaryRemoveTest;
    await dom.restore();
  }
});

test('browser preview adapter simulates settings updates', async () => {
  const dom = installReactDom();
  let fixture;
  try {
    fixture = await mountReactModule({
      stdin: {
        contents: 'export { SettingsProvider } from "./src/settings/store"; import { useSettings } from "./src/settings/store"; export function Probe() { globalThis.previewProbe = useSettings(); return null; }',
        resolveDir: process.cwd(),
      },
      plugins: [mockModules([
        [/^@tauri-apps\/api\/core$/, 'export const invoke = async () => { throw new Error("unexpected tauri invoke"); };'],
        [/^@tauri-apps\/api\/event$/, 'export const listen = async () => () => {};'],
      ])],
    }, import.meta.url);
    const { root, act, createElement, module: { SettingsProvider, Probe } } = fixture;
    await act(async () => root.render(createElement(SettingsProvider, null, createElement(Probe))));
    const current = () => globalThis.previewProbe;
    await act(async () => current().refreshEngineStatus());
    assert.equal(current().engineStatus, null);
    assert.equal(current().settings.learning_enabled, true);

    await act(async () => current().update({ type: 'learning', enabled: false }));
    assert.equal(current().settings.learning_enabled, false);

    await act(async () => current().update({ type: 'import_dictionary', path: 'C:/custom.dict.yaml' }));
    assert.ok(current().settings.dictionaries.some(item => item.file === 'custom.dict.yaml' && item.stale));

    await act(async () => current().update({ type: 'rebuild_dictionary' }));
    assert.equal(current().settings.dictionaries.every(item => !item.stale), true);
  } finally {
    if (fixture) await fixture.close();
    delete globalThis.previewProbe;
    await dom.restore();
  }
});
