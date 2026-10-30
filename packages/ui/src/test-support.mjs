import { Window } from 'happy-dom';
import { build } from 'esbuild';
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

export function bundleReactComponent(options) {
  return build({ bundle: true, write: false, format: 'esm', platform: 'node', jsx: 'automatic', packages: 'external', define: { __YIVACY_DEFAULT_KEY_MAPPINGS__: JSON.stringify(defaultRuntimeConfig.key_mappings) }, ...options });
}
