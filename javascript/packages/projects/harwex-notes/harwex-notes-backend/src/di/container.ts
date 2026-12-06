import { mkdtempSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createDataAccessService } from "../service/data-access-service/data-access-service.js";
import { createDbService, resolveStateDbLocation } from "../service/db-service/db-service.js";
import { createFsService } from "../service/fs-service/fs-service.js";
import { createRawService } from "../service/raw-service/raw-service.js";
import { createSearchService } from "../service/search-service/search-service.js";
import { createStateService } from "../service/state-service/state-service.js";
import { createSyncService } from "../service/sync-service/sync-service.js";
import { createVaultService } from "../service/vault-service/vault-service.js";
import { hasPathSet } from "../utils/path.js";
import { SAMPLE_VAULT, writeVaultSeed } from "../sample-vault/sample-vault.js";
import type { TDataAccessService } from "../service/data-access-service/data-access-service.types.js";
import type { TDbService } from "../service/db-service/db-service.types.js";
import type { TFsService } from "../service/fs-service/fs-service.types.js";
import type { TRawService } from "../service/raw-service/raw-service.types.js";
import type { TSearchService } from "../service/search-service/search-service.types.js";
import type { TStateService } from "../service/state-service/state-service.types.js";
import type { TSyncService } from "../service/sync-service/sync-service.types.js";
import type { TVaultService } from "../service/vault-service/vault-service.types.js";
import type { TWatch } from "../service/sync-service/sync-service.types.js";

type TServices = {
  vaultService: TVaultService;
  dataAccessService: TDataAccessService;
  dbService: TDbService;
  stateService: TStateService;
  rawService: TRawService;
  fsService: TFsService;
  searchService: TSearchService;
  syncService: TSyncService;
};

type TContainerOptions = {
  // The notes folder. Without it the services run on a copy of the sample vault in a
  // temp folder, which is removed by `dispose`.
  vaultPath: string | undefined;
  stateDbPath: string | undefined;
  // For tests: how long the sync service waits for the vault to go quiet, and how it
  // watches the folder.
  syncQuietMs?: number;
  syncWatch?: TWatch;
};

type TContainer = {
  services: TServices;
  // The folder the services actually read: VAULT_PATH, or the temp copy of the sample.
  vaultPath: string;
  isSampleVault: boolean;
  // Stops watching, closes the database and removes the temp copy of the sample vault.
  dispose: () => void;
};

const createSampleVaultCopy = (): string => {
  const vaultPath = realpathSync(mkdtempSync(path.join(tmpdir(), "harwex-notes-sample-")));

  writeVaultSeed(vaultPath, SAMPLE_VAULT);

  return vaultPath;
};

// The one place that builds the services and knows their order. Every service gets the
// services it needs as arguments. Reads the vault before it returns, so a vault that
// cannot be opened fails here.
const createContainer = async (options: TContainerOptions): Promise<TContainer> => {
  const isSampleVault = !hasPathSet(options.vaultPath);
  const vaultPath = hasPathSet(options.vaultPath) ? path.resolve(options.vaultPath) : createSampleVaultCopy();

  const removeSampleCopy = () => {
    if (isSampleVault) {
      rmSync(vaultPath, { recursive: true, force: true });
    }
  };

  // The state of the sample vault lives in memory: the copy is gone after a restart anyway.
  const stateDbLocation = resolveStateDbLocation({ stateDbPath: options.stateDbPath, vaultPath: options.vaultPath });

  const vaultService = createVaultService();
  const dataAccessService = createDataAccessService({ vaultService, vaultPath });

  try {
    await dataAccessService.preload();
  } catch (error) {
    removeSampleCopy();
    throw error;
  }

  const dbService = createDbService({ location: stateDbLocation });
  const stateService = createStateService({ dbService });
  const rawService = createRawService({ dataAccessService });
  const fsService = createFsService({ dataAccessService, stateService, rawService });
  const searchService = createSearchService({ dataAccessService });
  const syncService = createSyncService({
    dataAccessService,
    quietMs: options.syncQuietMs,
    watch: options.syncWatch,
  });

  const services: TServices = {
    vaultService,
    dataAccessService,
    dbService,
    stateService,
    rawService,
    fsService,
    searchService,
    syncService,
  };

  const dispose = () => {
    syncService.close();
    dbService.close();
    removeSampleCopy();
  };

  return { services, vaultPath, isSampleVault, dispose };
};

export { createContainer };
export type { TContainer, TContainerOptions, TServices };
