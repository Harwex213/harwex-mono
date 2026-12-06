import { createHTTPServer } from "@trpc/server/adapters/standalone";
import path from "node:path";

import type { TContext } from "./core/trpc.js";
import { API_PREFIX } from "./core/constants.js";
import { getEnvs } from "./core/env-params.js";
import { isOpaqueOriginAssetLoad, isSameOriginRequest } from "./core/origin-guard.js";

import { createRawMiddleware } from "./middleware/raw-middleware.js";
import { createStaticMiddleware } from "./middleware/static-middleware.js";

import { FsDataAccess } from "./data-access/fs-data-access.js";
import { createMemoryVaultFs } from "./data-access/memory-vault-fs.js";
import { createNodeVaultFs } from "./data-access/node-vault-fs.js";
import { SAMPLE_VAULT, SAMPLE_VAULT_PATH } from "./data-access/sample-vault.js";
import { openStateDb, resolveStateDbLocation } from "./data-access/state-db.js";
import { StateStore } from "./data-access/state-store.js";

import { appRouter } from "./router/index.js";

import { RAW_URL_PREFIX } from "./service/raw-service.js";
import { createVaultChanges, startVaultSync } from "./service/sync-service.js";

import { hasPathSet } from "./utils/path.js";

const createDataAcess = (vaultPath: string | undefined): FsDataAccess => {
  const hasPassedVaultPath = vaultPath === undefined || vaultPath.length === 0;

  if (!hasPathSet(vaultPath)) {
    console.log("VAULT_PATH is not set: serving the in-memory sample vault");
    
    const vaultFs = createMemoryVaultFs(SAMPLE_VAULT_PATH, SAMPLE_VAULT);

    return new FsDataAccess(vaultFs, SAMPLE_VAULT_PATH);
  }

  const vaultFs = createNodeVaultFs();

  return new FsDataAccess(vaultFs, vaultPath);
}

const createStateStore = (stateDbLocation: string): StateStore => {
  try {
    const database = openStateDb(stateDbLocation);
  
    return new StateStore(database);
  } catch (error) {
    console.error(`Cannot open the state database at ${stateDbLocation}: ${error instanceof Error ? error.message : String(error)}`);
    console.error("UI state is kept in memory until the next start");

    const database = openStateDb(":memory:");

    return new StateStore(database);
  }
};

const main = async () => {
  const {
    port,
    vaultPath,
    stateDbPath,
    staticDir,
  } = getEnvs();

  const dataAccess = createDataAcess(vaultPath);

  const stateDbLocation = resolveStateDbLocation(stateDbPath, vaultPath);
  const stateStore = createStateStore(stateDbLocation);

  const vaultChanges = createVaultChanges();

  const serveStatic = createStaticMiddleware({ rootDir: staticDir, apiPrefix: API_PREFIX });
  const serveRaw = createRawMiddleware(dataAccess);

  const server = createHTTPServer({
    router: appRouter,
    createContext: (): TContext => ({ dataAccess, stateStore, vaultChanges }),
    basePath: `${API_PREFIX}/`,
    middleware: (req, res, next) => {
      const pathname = new URL(req.url ?? "/", "http://localhost").pathname;

      if (pathname.startsWith(`${RAW_URL_PREFIX}/`)) {
        res.setHeader("Vary", "Origin");
        if (isOpaqueOriginAssetLoad(req)) {
          res.setHeader("Access-Control-Allow-Origin", "*");
        }

        serveRaw(req, res);

        return;
      }

      if (pathname.startsWith(`${API_PREFIX}/`) && !isSameOriginRequest(req)) {
        res.writeHead(403, { "Content-Type": "text/plain; charset=utf-8" });
        res.end("Requests from another origin are refused");

        return;
      }

      serveStatic(req, res, next);
    },
  });

  try {
    await dataAccess.preload();
  } catch (error) {
    console.error(`Cannot open the vault: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }

  if (hasPathSet(vaultPath)) {
    startVaultSync({ dataAccess, vaultPath: path.resolve(vaultPath), changes: vaultChanges });
  }

  server.listen(port, () => {
    console.log(`harwex-notes-backend listening on http://localhost:${port}`);
    console.log(`  api:    http://localhost:${port}${API_PREFIX}`);
    console.log(`  static: ${staticDir}`);
    console.log(`  state:  ${stateDbLocation}`);
  });
};

void main();
