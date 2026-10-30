import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

export const defaultRuntimeConfig = JSON.parse(execFileSync("cargo", ["run", "--quiet", "--locked", "--offline", "--package", "xtask", "--", "default-config"], {
  cwd: fileURLToPath(new URL("../../", import.meta.url)),
  encoding: "utf8",
  stdio: ["ignore", "pipe", "inherit"],
}));
