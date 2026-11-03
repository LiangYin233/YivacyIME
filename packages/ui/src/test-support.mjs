import { Window } from 'happy-dom';
import { build } from 'esbuild';
import { writeFile, unlink } from 'node:fs/promises';
import { defaultRuntimeConfig } from '../default-config.mjs';

export function installReactDom() {
  const window = new Window();
  const previous = new Map();
  for (const name of ['window', 'document', 'navigator', 'HTMLElement', 'Element']) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, value: name === 'window' ? window : window[name] });
  }
  const previousAct = Object.getOwnPropertyDescriptor(globalThis, 'IS_REACT_ACT_ENVIRONMENT');
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  return { window, async restore() {
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else delete globalThis[name];
    }
    if (previousAct) Object.defineProperty(globalThis, 'IS_REACT_ACT_ENVIRONMENT', previousAct);
    else delete globalThis.IS_REACT_ACT_ENVIRONMENT;
    await window.happyDOM.close();
  } };
}

let moduleSerial = 0;

export function mockModules(modules) {
  return { name: 'test-modules', setup(builder) {
    for (const [index, [filter, contents]] of modules.entries()) {
      const namespace = `test-module-${index}`;
      builder.onResolve({ filter }, ({ path }) => ({ path, namespace }));
      builder.onLoad({ filter: /.*/, namespace }, ({ path }) => ({
        contents: typeof contents === 'function' ? contents(path) : contents,
      }));
    }
  } };
}

export async function loadTestModule(options, baseUrl) {
  const bundled = await build({ bundle: true, write: false, format: 'esm', platform: 'node', jsx: 'automatic', packages: 'external', define: { __YIVACY_DEFAULT_KEY_MAPPINGS__: JSON.stringify(defaultRuntimeConfig.key_mappings) }, ...options });
  const modulePath = new URL(`./.react-test-${process.pid}-${moduleSerial++}.mjs`, baseUrl);
  await writeFile(modulePath, bundled.outputFiles[0].text);
  try {
    return await import(modulePath.href);
  } finally {
    await unlink(modulePath);
  }
}

export async function mountReactModule(options, baseUrl) {
  const module = await loadTestModule(options, baseUrl);
  const { act, createElement } = await import('react');
  const { createRoot } = await import('react-dom/client');
  const root = createRoot(document.body);
  return { module, root, act, createElement, close: () => act(async () => root.unmount()) };
}
