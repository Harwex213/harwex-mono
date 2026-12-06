import { createHTTPServer } from "@trpc/server/adapters/standalone";

import type { TContext } from "./core/trpc.js";
import { API_PREFIX } from "./core/constants.js";
import { getEnvs } from "./core/env-params.js";
import { isOpaqueOriginAssetLoad, isSameOriginRequest } from "./core/origin-guard.js";

import { createContainer } from "./di/container.js";
import type { TContainer } from "./di/container.js";

import { createRawMiddleware } from "./middleware/raw-middleware.js";
import { createStaticMiddleware } from "./middleware/static-middleware.js";

import { appRouter } from "./router/app-router.js";

import { RAW_URL_PREFIX } from "./service/raw-service/raw-service.js";

const openContainer = async (options: Parameters<typeof createContainer>[0]): Promise<TContainer> => {
  try {
    return await createContainer(options);
  } catch (error) {
    console.error(`Cannot open the vault: ${error instanceof Error ? error.message : String(error)}`);
    process.exit(1);
  }
};

// The temp copy of the sample vault is removed on the way out.
const disposeOnExit = (container: TContainer) => {
  process.once("exit", () => {
    container.dispose();
  });

  for (const signal of ["SIGINT", "SIGTERM"] as const) {
    process.once(signal, () => {
      process.exit(0);
    });
  }
};

const main = async () => {
  const {
    port,
    vaultPath,
    stateDbPath,
    staticDir,
  } = getEnvs();

  const container = await openContainer({ vaultPath, stateDbPath });
  const { services } = container;

  disposeOnExit(container);

  if (container.isSampleVault) {
    console.log(`VAULT_PATH is not set: serving a copy of the sample vault from ${container.vaultPath}`);
  }

  const serveStatic = createStaticMiddleware({ rootDir: staticDir, apiPrefix: API_PREFIX });
  const serveRaw = createRawMiddleware(services.rawService);

  const server = createHTTPServer({
    router: appRouter,
    createContext: (): TContext => services,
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

  services.syncService.start();

  server.listen(port, () => {
    console.log(`harwex-notes-backend listening on http://localhost:${port}`);
    console.log(`  api:    http://localhost:${port}${API_PREFIX}`);
    console.log(`  static: ${staticDir}`);
    console.log(`  state:  ${services.dbService.location}`);
  });
};

void main();
