import { readFileSync } from "node:fs";
import { resolve } from "node:path";

/**
 * Read `[package].version` from `<repoRoot>/Cargo.toml`, or `undefined` if
 * unreadable (e.g. outside the monorepo).
 * @param {string} repoRoot
 * @returns {string | undefined}
 */
export function readCargoVersion(repoRoot) {
  try {
    const text = readFileSync(resolve(repoRoot, "Cargo.toml"), "utf8");
    let inPackage = false;
    for (const raw of text.split("\n")) {
      const line = raw.trim();
      if (line.startsWith("[")) {
        inPackage = line === "[package]";
        continue;
      }
      if (inPackage) {
        const m = line.match(/^version\s*=\s*"([^"]+)"/);
        if (m) return m[1];
      }
    }
  } catch {
    // Cargo.toml unreadable outside the monorepo — fall through.
  }
  return undefined;
}

/**
 * Resolve the app version in priority order:
 *   1. `APP_VERSION` env
 *   2. `[package].version` in `<repoRoot>/Cargo.toml`
 *   3. `"0.1.0"` fallback
 * @param {string} repoRoot
 * @returns {string}
 */
export function resolveAppVersion(repoRoot) {
  return process.env.APP_VERSION || readCargoVersion(repoRoot) || "0.1.0";
}
