import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { tmpdir } from "node:os";
import { env } from "node:process";
import { join, resolve } from "node:path";

function previewDataDirectory() {
  if (env.YIVACY_DATA_DIR !== undefined) return resolve(env.YIVACY_DATA_DIR);
  return resolve(join(env.LOCALAPPDATA ?? tmpdir(), "YivacyIME"));
}

export default defineConfig(({ command }) => ({
  clearScreen: false,
  plugins: [react()],
  optimizeDeps: { entries: ["index.html"] },
  define: command === "serve"
    ? { __YIVACY_PREVIEW_DATA_DIR__: JSON.stringify(previewDataDirectory()) }
    : undefined,
  server: {
    host: "127.0.0.1", port: 1420, strictPort: true,
    watch: { ignored: ["**/src-tauri/target/**"] },
  },
}));
