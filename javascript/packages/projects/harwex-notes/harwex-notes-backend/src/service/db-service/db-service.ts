import { mkdirSync } from "node:fs";
import path from "node:path";
import { DatabaseSync } from "node:sqlite";
import { STATE_DIR_NAME } from "../../core/constants.js";
import { hasPathSet } from "../../utils/path.js";
import type { TDbService, TDbServiceDeps, TStateDbLocationInput } from "./db-service.types.js";

const STATE_DB_FILE_NAME = "state.sqlite";
const IN_MEMORY_DB = ":memory:";

// `STATE_DB_PATH` first, then the state folder of the vault, then memory.
const resolveStateDbLocation = (input: TStateDbLocationInput): string => {
  if (hasPathSet(input.stateDbPath)) {
    return input.stateDbPath;
  }

  if (hasPathSet(input.vaultPath)) {
    return path.join(path.resolve(input.vaultPath), STATE_DIR_NAME, STATE_DB_FILE_NAME);
  }

  return IN_MEMORY_DB;
};

// Each entry moves the schema one version up. `PRAGMA user_version` holds how many have
// run. Append new entries; never edit one that has shipped.
const MIGRATIONS: readonly string[] = [
  `
    CREATE TABLE tree_state (
      id INTEGER PRIMARY KEY CHECK (id = 1),
      selected_path TEXT
    );
    CREATE TABLE tree_expanded (
      path TEXT PRIMARY KEY
    );
    CREATE TABLE node_state (
      path TEXT NOT NULL,
      key TEXT NOT NULL,
      value TEXT NOT NULL,
      PRIMARY KEY (path, key)
    );
    CREATE TABLE settings (
      key TEXT PRIMARY KEY,
      value TEXT NOT NULL
    );
  `,
];

const runInTransaction = (database: DatabaseSync, task: () => void): void => {
  database.exec("BEGIN");

  try {
    task();
    database.exec("COMMIT");
  } catch (error) {
    database.exec("ROLLBACK");
    throw error;
  }
};

const readSchemaVersion = (database: DatabaseSync): number => {
  const row = database.prepare("PRAGMA user_version").get() as { user_version: number } | undefined;

  return row?.user_version ?? 0;
};

const migrate = (database: DatabaseSync) => {
  const version = readSchemaVersion(database);

  if (version > MIGRATIONS.length) {
    throw new Error(`The state database is version ${version}, newer than this app (${MIGRATIONS.length})`);
  }

  for (let index = version; index < MIGRATIONS.length; index += 1) {
    runInTransaction(database, () => {
      database.exec(MIGRATIONS[index] as string);
      database.exec(`PRAGMA user_version = ${index + 1}`);
    });
  }
};

const openDatabase = (location: string): DatabaseSync => {
  if (location !== IN_MEMORY_DB) {
    mkdirSync(path.dirname(location), { recursive: true });
  }

  const database = new DatabaseSync(location);

  migrate(database);

  return database;
};

// A file that cannot be opened does not stop the backend. The UI state is then kept in
// memory until the next start.
const createDbService = (deps: TDbServiceDeps): TDbService => {
  let database: DatabaseSync;
  let location = deps.location;

  try {
    database = openDatabase(location);
  } catch (error) {
    console.error(`Cannot open the state database at ${location}: ${error instanceof Error ? error.message : String(error)}`);
    console.error("UI state is kept in memory until the next start");

    location = IN_MEMORY_DB;
    database = openDatabase(location);
  }

  return {
    database,
    location,
    transaction: (task) => {
      runInTransaction(database, task);
    },
    close: () => {
      database.close();
    },
  };
};

export { IN_MEMORY_DB, createDbService, resolveStateDbLocation };
