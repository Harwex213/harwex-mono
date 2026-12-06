import { existsSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { createContainer } from "./container.js";
import { IN_MEMORY_DB } from "../service/db-service/db-service.js";
import { writeVaultSeed } from "../sample-vault/sample-vault.js";
import type { TContainer, TContainerOptions } from "./container.js";
import type { TVaultSeed } from "../sample-vault/sample-vault.js";

// Looks at the disk of a test vault the way the app left it. Paths are relative to the
// vault and use "/".
type TTestDisk = {
  readText: (relativePath: string) => string | undefined;
  exists: (relativePath: string) => boolean;
  // Every file and folder below the vault root, sorted, with the platform separator.
  listPaths: () => readonly string[];
  absolute: (relativePath: string) => string;
};

type TTestContainer = TContainer & {
  disk: TTestDisk;
};

type TTestContainerOptions = Pick<TContainerOptions, "syncQuietMs" | "syncWatch">;

const createTestDisk = (vaultPath: string): TTestDisk => {
  const absolute = (relativePath: string) => path.join(vaultPath, ...relativePath.split("/"));

  const readText = (relativePath: string): string | undefined => {
    try {
      return readFileSync(absolute(relativePath), "utf8");
    } catch {
      return undefined;
    }
  };

  const exists = (relativePath: string): boolean => existsSync(absolute(relativePath));

  const listPaths = (): readonly string[] => {
    const found: string[] = [];

    const walk = (relativeDir: string) => {
      for (const entry of readdirSync(path.join(vaultPath, relativeDir), { withFileTypes: true })) {
        const relativePath = path.join(relativeDir, entry.name);
        found.push(relativePath);

        if (entry.isDirectory()) {
          walk(relativePath);
        }
      }
    };

    walk("");

    return found.sort();
  };

  return { readText, exists, listPaths, absolute };
};

// The services on a real vault in a fresh temp folder, filled from `seed`, with the state
// database in memory. Call `dispose` when the test is done: it removes the folder.
const createTestContainer = async (seed: TVaultSeed, options: TTestContainerOptions = {}): Promise<TTestContainer> => {
  const vaultPath = realpathSync(mkdtempSync(path.join(tmpdir(), "harwex-notes-test-")));

  writeVaultSeed(vaultPath, seed);

  const container = await createContainer({ vaultPath, stateDbPath: IN_MEMORY_DB, ...options });
  const dispose = () => {
    container.dispose();
    // The container keeps a folder it did not create, so the test removes it here.
    rmSync(vaultPath, { recursive: true, force: true });
  };

  return { ...container, dispose, disk: createTestDisk(vaultPath) };
};

export { createTestContainer };
export type { TTestContainer, TTestDisk };
