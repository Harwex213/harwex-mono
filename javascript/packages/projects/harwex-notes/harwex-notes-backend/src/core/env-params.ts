import path from "node:path";
import { fileURLToPath } from "node:url";
import { DEFAULT_PORT } from "./constants.js";

type TEnvParams = {
  vaultPath: string | undefined;
  stateDbPath: string | undefined;
  staticDir: string;
  port: number;
};

const getEnvs = (): TEnvParams => {
  const getDefaultStaticDir = () => path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../../static");

  const port = Number(process.env.PORT ?? DEFAULT_PORT);
  const vaultPath = process.env.VAULT_PATH;
  const stateDbPath = process.env.STATE_DB_PATH;
  const staticDir = process.env.STATIC_DIR ?? getDefaultStaticDir();

  return {
    port,
    vaultPath,
    stateDbPath,
    staticDir,
  };
};

export { getEnvs };
