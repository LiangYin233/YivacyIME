import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { env } from "node:process";
import { join, resolve } from "node:path";
import { defaultRuntimeConfig } from "./default-config.mjs";

const appVersion = JSON.parse(readFileSync(new URL("./package.json", import.meta.url), "utf8")).version as string;

function previewDataDirectory() {
  if (env.YIVACY_DATA_DIR !== undefined) return resolve(env.YIVACY_DATA_DIR);
  return resolve(join(env.LOCALAPPDATA ?? tmpdir(), "YivacyIME"));
}

export default defineConfig(({ command }) => ({
  clearScreen: false,
  plugins: [react()],
  optimizeDeps: { entries: ["index.html"] },
  define: {
    __APP_VERSION__: JSON.stringify(appVersion),
    __YIVACY_DEFAULT_KEY_MAPPINGS__: JSON.stringify(defaultRuntimeConfig.key_mappings),
    ...(command === "serve"
      ? { __YIVACY_PREVIEW_DATA_DIR__: JSON.stringify(previewDataDirectory()) }
      : {}),
  },
  server: {
    host: "127.0.0.1", port: 1420, strictPort: true,
    watch: { ignored: ["**/src-tauri/target/**"] },
  },
}));
