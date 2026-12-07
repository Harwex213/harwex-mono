import { spawnSync } from "node:child_process";
import { cpSync, mkdirSync, rmSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

// Where the built app ends up. The backend serves this folder as its web root.
const packageDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const distDir = path.join(packageDir, "dist");
const staticDir = path.resolve(packageDir, "../harwex-notes-backend/static");

// The api url baked into the bundle. The backend serves the app, so the api sits on the same
// origin. Override with `API_URL=... yarn build:static`.
const DEFAULT_API_URL = "/api";
const apiUrl = process.env.API_URL ?? DEFAULT_API_URL;

console.log(`Building with API_URL=${apiUrl}`);

// Extra arguments go to rspack as they are: `--env v2` builds the v2 shell.
const rspackArgs = process.argv.slice(2).join(" ");

const build = spawnSync(`yarn rspack build ${rspackArgs}`, {
  cwd: packageDir,
  stdio: "inherit",
  shell: true,
  env: { ...process.env, API_URL: apiUrl },
});

if (build.error) {
  console.error(`Failed to run rspack build: ${build.error.message}`);
  process.exit(1);
}

if (build.status !== 0) {
  process.exit(build.status ?? 1);
}

rmSync(staticDir, { recursive: true, force: true });
mkdirSync(staticDir, { recursive: true });
cpSync(distDir, staticDir, { recursive: true });

console.log(`Copied ${distDir} -> ${staticDir}`);
