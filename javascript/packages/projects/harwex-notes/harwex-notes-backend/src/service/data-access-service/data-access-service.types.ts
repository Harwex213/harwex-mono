import type { TVaultService } from "../vault-service/vault-service.types.js";
import type { TFsNode, TFsNodeKind } from "@hw/harwex-notes-protocol";

type TChangedFile = {
  nodeId: string;
  version: string;
};

// What a sync with the disk found. `nodes` is the whole new tree when entries were added,
// removed or renamed, and null when the structure stayed the same.
type TDiskSync = {
  nodes: readonly TFsNode[] | null;
  changedFiles: readonly TChangedFile[];
};

// One change of the tree. `edit` gets the current tree and returns the new one. `after`
// runs once the new tree is on disk, for writes that need the node in place first.
type TTreeEdit<T> = (nodes: readonly TFsNode[]) => {
  nodes: TFsNode[];
  result: T;
  after?: () => Promise<void>;
};

// The vault held in memory as a flat list of nodes, with the disk behind it.
//
// Ids are stable for the life of the process: a rename or a move keeps the id, so open
// tabs can follow the node (MUT-14, MUT-24). A change made outside the app keeps the id
// of every entry whose path did not change (SYNC-2).
type TDataAccessService = {
  readonly vaultPath: string;
  readonly tree: readonly TFsNode[];

  // Reads the whole vault into `tree`. Until it resolves, `tree` is empty and every
  // other method finds no node.
  preload: () => Promise<void>;

  // Applies one tree edit under the lock and writes the difference to disk. When the
  // disk refuses, the tree goes back to the last state on disk and the error is rethrown.
  mutate: <T>(edit: TTreeEdit<T>) => Promise<T>;

  // Runs `task` after every mutation and task queued before it. The next ones wait until
  // `task` settles.
  runExclusive: <T>(task: () => Promise<T>) => Promise<T>;

  applyDiskChanges: (changedPaths: ReadonlySet<string> | null) => Promise<TDiskSync>;

  readFileSize: (nodeId: string) => Promise<number>;
  readFileVersion: (nodeId: string) => Promise<string | null>;
  readFileKind: (name: string) => TFsNodeKind;
  readFile: (nodeId: string) => Promise<Uint8Array>;

  // Returns the file version after the write.
  writeFile: (nodeId: string, data: Uint8Array) => Promise<string>;

  // The names from the vault root down to the node. The caller joins them with the
  // separator it needs. `null` is the root and has no names.
  readNodeSegments: (nodes: readonly TFsNode[], nodeId: string | null) => string[];
  // True for a path the tree never lists. `relativePath` uses the platform separator.
  isIgnoredRelativePath: (relativePath: string) => boolean;
};

type TDataAccessServiceDeps = {
  vaultService: TVaultService;
  vaultPath: string;
};

export type {
  TChangedFile,
  TDiskSync,
  TTreeEdit,
  TDataAccessService,
  TDataAccessServiceDeps,
};
