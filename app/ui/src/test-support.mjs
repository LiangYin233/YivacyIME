import { createRequire } from "node:module";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { act } from "react";
import { createRoot } from "react-dom/client";
import * as esbuild from "esbuild";
import { Window } from "happy-dom";

const uiRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const require = createRequire(import.meta.url);
const appVersion = JSON.parse(readFileSync(new URL("../package.json", import.meta.url), "utf8")).version;
const candidateThemes = JSON.parse(readFileSync(new URL("../candidate-themes.json", import.meta.url), "utf8"));

const REACT_EXTERNALS = new Map(
  ["react", "react-dom", "react-dom/client", "react/jsx-runtime"].map((specifier) => [
    specifier,
    pathToFileURL(require.resolve(specifier)).href,
  ]),
);

let moduleSeq = 0;

class FallbackResizeObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}

export function createDefaultCandidateUi() {
  return {
    layout: "horizontal",
    candidates_per_page: 7,
    colors: { ...candidateThemes.find((theme) => theme.id === "green").colors },
    dark_colors: { ...candidateThemes.find((theme) => theme.id === "dark").colors },
    enter_ms: 100,
    exit_ms: 100,
    highlight_ms: 140,
    candidate_menu_enabled: true,
  };
}

export function createSampleSettings(overrides = {}) {
  return {
    candidate_ui: createDefaultCandidateUi(),
    extensions: { emoji_enabled: true, symbol_enabled: true, opencc_profile: "unchanged" },
    candidate_tags: { gram: true, user: true, onnx: true, correction: true },
    learning_enabled: true,
    octagram_context_enabled: false,
    reranker_enabled: true,
    reranker_context_enabled: true,
    first_letter_abbreviation: true,
    retroflex_abbreviation: true,
    fuzzy_pinyin: {
      zh_z: false,
      ch_c: false,
      sh_s: false,
      an_ang: false,
      en_eng: false,
      in_ing: false,
      n_l: false,
      f_h: false,
    },
    data_dir: "C:\\Users\\test\\AppData\\Local\\YivacyIME",
    log_level: "warn",
    dictionaries: [],
    octagram_model: null,
    toggle_input_shortcuts: ["shift"],
    paired_symbols: false,
    paging_shortcuts: ["page_up_down", "minus_equals"],
    ...overrides,
  };
}

export function installUiDom({ invokeHandler } = {}) {
  const win = new Window({ url: "http://localhost/" });
  const listeners = new Map();
  const invokeCalls = [];
  const modalDialogs = [];

  win.__TAURI_INTERNALS__ = {};
  win.confirm = () => true;

  // happy-dom does not model the native top layer, so track showModal() calls.
  const dialogPrototype = win.HTMLDialogElement.prototype;
  const showModal = dialogPrototype.showModal;
  dialogPrototype.showModal = function () {
    showModal.call(this);
    modalDialogs.push(this);
  };

  const bridge = {
    invokeCalls,
    async invoke(cmd, args) {
      invokeCalls.push({ cmd, args });
      const result = await invokeHandler?.(cmd, args);
      return cmd === "settings_window_visible" ? result ?? true : result;
    },
    listen(eventName, handler) {
      let set = listeners.get(eventName);
      if (!set) {
        set = new Set();
        listeners.set(eventName, set);
      }
      set.add(handler);
      return () => set.delete(handler);
    },
    emit(eventName, payload) {
      const set = listeners.get(eventName);
      if (!set) return;
      for (const handler of [...set]) {
        handler({ event: eventName, payload });
      }
    },
  };

  const replacements = {
    IS_REACT_ACT_ENVIRONMENT: true,
    window: win,
    document: win.document,
    navigator: win.navigator,
    HTMLElement: win.HTMLElement,
    HTMLSelectElement: win.HTMLSelectElement,
    Element: win.Element,
    Node: win.Node,
    Event: win.Event,
    MessageEvent: win.MessageEvent,
    KeyboardEvent: win.KeyboardEvent,
    MouseEvent: win.MouseEvent,
    getComputedStyle: win.getComputedStyle.bind(win),
    requestAnimationFrame: win.requestAnimationFrame?.bind(win)
      ?? ((cb) => win.setTimeout(() => cb(Date.now()), 0)),
    cancelAnimationFrame: win.cancelAnimationFrame?.bind(win)
      ?? ((id) => win.clearTimeout(id)),
    ResizeObserver: win.ResizeObserver ?? FallbackResizeObserver,
    MutationObserver: win.MutationObserver,
    localStorage: win.localStorage,
    __YIVACY_TEST_BRIDGE__: bridge,
  };
  const globalKeys = Object.keys(replacements);
  const previousDescriptors = new Map(
    globalKeys.map((key) => [key, Object.getOwnPropertyDescriptor(globalThis, key)]),
  );

  for (const [key, value] of Object.entries(replacements)) {
    Object.defineProperty(globalThis, key, {
      value,
      configurable: true,
      writable: true,
      enumerable: true,
    });
  }

  return {
    window: win,
    document: win.document,
    bridge,
    modalDialogs,
    async cleanup() {
      await win.happyDOM.close();
      for (const key of globalKeys) {
        const previous = previousDescriptors.get(key);
        if (previous === undefined) {
          delete globalThis[key];
        } else {
          Object.defineProperty(globalThis, key, previous);
        }
      }
    },
  };
}

const uiTestPlugin = {
  name: "yivacy-ui-test",
  setup(build) {
    build.onResolve({ filter: /^(react|react-dom|react-dom\/client|react\/jsx-runtime)$/ }, (args) => ({
      path: REACT_EXTERNALS.get(args.path),
      external: true,
    }));

    build.onResolve({ filter: /^@tauri-apps\// }, (args) => ({
      path: args.path,
      namespace: "yivacy-tauri-shim",
    }));
    build.onLoad({ filter: /.*/, namespace: "yivacy-tauri-shim" }, (args) => {
      if (args.path === "@tauri-apps/api/core") {
        return {
          contents: "export function invoke(cmd, args) { return globalThis.__YIVACY_TEST_BRIDGE__.invoke(cmd, args); }",
          loader: "js",
        };
      }
      if (args.path === "@tauri-apps/api/event") {
        return {
          contents: "export function listen(name, handler) { return Promise.resolve(globalThis.__YIVACY_TEST_BRIDGE__.listen(name, handler)); }",
          loader: "js",
        };
      }
      return {
        contents: [
          "export async function open(options) { return await globalThis.__YIVACY_TEST_BRIDGE__.invoke('plugin:dialog|open', { options }) ?? null; }",
          "export async function save(options) { return await globalThis.__YIVACY_TEST_BRIDGE__.invoke('plugin:dialog|save', { options }) ?? null; }",
        ].join("\n"),
        loader: "js",
      };
    });

    build.onResolve({ filter: /^@mui\/icons-material\// }, (args) => ({
      path: args.path,
      namespace: "yivacy-mui-icon-stub",
    }));
    build.onLoad({ filter: /.*/, namespace: "yivacy-mui-icon-stub" }, () => ({
      contents: "export default function MockIcon() { return null; }",
      loader: "js",
    }));

    build.onResolve({ filter: /\.(svg|png|scss|css)(\?.*)?$/ }, (args) => ({
      path: args.path,
      namespace: "yivacy-asset-stub",
    }));
    build.onLoad({ filter: /.*/, namespace: "yivacy-asset-stub" }, (args) => ({
      contents: args.path.includes(".svg") || args.path.includes(".png")
        ? 'export default "data:image/svg+xml,";'
        : 'export default "";',
      loader: "js",
    }));
  },
};

export async function loadUiModules(entries) {
  const names = Object.keys(entries);
  const imports = names
    .map((key, index) => `import * as m${index} from ${JSON.stringify(resolve(uiRoot, entries[key]))};`)
    .join("\n");
  const exportsList = names.map((key, index) => `${JSON.stringify(key)}: m${index}`).join(", ");
  const result = await esbuild.build({
    stdin: {
      contents: `${imports}\nexport const modules = { ${exportsList} };\n`,
      resolveDir: uiRoot,
      loader: "ts",
    },
    bundle: true,
    write: false,
    format: "esm",
    platform: "browser",
    jsx: "automatic",
    plugins: [uiTestPlugin],
    define: {
      __APP_VERSION__: JSON.stringify(appVersion),
      __YIVACY_PREVIEW_DATA_DIR__: '""',
    },
  });
  const code = `${result.outputFiles[0].text}\n// yivacy-test-seq=${++moduleSeq}\n`;
  const mod = await import(`data:text/javascript;base64,${Buffer.from(code, "utf8").toString("base64")}`);
  return mod.modules;
}

export async function loadUiModule(relPath) {
  const { entry } = await loadUiModules({ entry: relPath });
  return entry;
}

export async function flushUi(rounds = 3) {
  for (let i = 0; i < rounds; i += 1) {
    await act(async () => {
      await new Promise((resolvePromise) => setTimeout(resolvePromise, 0));
    });
  }
}

export async function mountReact(element) {
  const container = document.createElement("div");
  container.id = "app-root";
  document.body.appendChild(container);
  const root = createRoot(container);
  await act(async () => {
    root.render(element);
  });
  await flushUi();
  return {
    container,
    async unmount() {
      await act(async () => {
        root.unmount();
      });
      container.remove();
    },
  };
}

export async function clickElement(element) {
  await act(async () => {
    element.click();
  });
  await flushUi(2);
}

export async function setSelectValue(select, value) {
  const setter = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value")?.set;
  await act(async () => {
    setter?.call(select, String(value));
    select.dispatchEvent(new window.Event("change", { bubbles: true }));
  });
  await flushUi(2);
}
