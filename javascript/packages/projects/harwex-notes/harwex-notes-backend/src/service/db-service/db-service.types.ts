import type { DatabaseSync } from "node:sqlite";

type TStateDbLocationInput = {
  stateDbPath: string | undefined;
  vaultPath: string | undefined;
};

// The SQLite database that holds the UI state, migrated to the current schema.
type TDbService = {
  readonly database: DatabaseSync;
  // Where the database actually lives. `:memory:` when the file could not be opened.
  readonly location: string;
  transaction: (task: () => void) => void;
  close: () => void;
};

type TDbServiceDeps = {
  location: string;
};

export type {
  TStateDbLocationInput,
  TDbService,
  TDbServiceDeps,
};
