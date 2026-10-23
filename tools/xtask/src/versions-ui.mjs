import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const [root, version] = process.argv.slice(2);
for (const relative of ["packages/ui/package.json", "packages/ui/package-lock.json", "packages/ui/src-tauri/tauri.conf.json"]) {
  const path = join(root, relative);
  const document = JSON.parse(readFileSync(path, "utf8"));
  document.version = version;
  if (relative.endsWith("package-lock.json")) document.packages[""].version = version;
  writeFileSync(path, `${JSON.stringify(document, null, 2)}\n`);
}
