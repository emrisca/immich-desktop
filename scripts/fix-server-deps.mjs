/**
 * Fixes to the server's dependencies, applied after `pnpm deploy`. They cannot
 * go in the Immich patch, which only covers Immich's own source.
 */
import { readFileSync, writeFileSync } from "node:fs";
import path from "node:path";

/**
 * FUTO Backups loads its database migrations with `import()` on a bare path,
 * which Node refuses on Windows (`C:` reads as a URL scheme).
 */
export function fixServerDeps(serverDir) {
  const file = path.join(
    serverDir,
    "node_modules/@futo-org/backups-orchestrator-api/dist/repositories/database.repository.js",
  );
  const source = readFileSync(file, "utf8");
  const before = "path: { join },";
  if (!source.includes(before)) {
    if (source.includes("pathToFileURL")) return;
    throw new Error(`${file} changed upstream; check whether the Windows fix is still needed`);
  }
  const fixed = source.replace(before, "path: { join: (...parts) => pathToFileURL(join(...parts)).href },");
  writeFileSync(file, `import { pathToFileURL } from 'node:url';\n${fixed}`);
}
