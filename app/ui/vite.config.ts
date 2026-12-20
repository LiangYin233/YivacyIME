import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { env } from "node:process";
import { join, resolve } from "node:path";

const packageVersion = JSON.parse(readFileSync(new URL("./package.json", import.meta.url), "utf8")).version as string;
const appVersion = env.YIVACY_BUILD_VERSION?.trim() || packageVersion;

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
    ...(command === "serve"
      ? { __YIVACY_PREVIEW_DATA_DIR__: JSON.stringify(previewDataDirectory()) }
      : {}),
  },
  server: {
    host: "127.0.0.1", port: 1420, strictPort: true,
    fs: { allow: [resolve("../..")] },
    watch: { ignored: ["**/src-tauri/target/**"] },
  },
}));
