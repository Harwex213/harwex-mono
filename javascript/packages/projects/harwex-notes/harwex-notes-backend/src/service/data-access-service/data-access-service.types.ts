import type { TVaultService } from "../vault-service/vault-service.types.js";
import type { TFsNode, TFsNodeKind } from "@hw/harwex-notes-protocol";

// A file whose content changed on disk, with the version it has now.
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

// One change of the tree. `edit` gets the current tree and answers the new one. `after`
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

  // Reads the whole vault. Runs once, before the first request.
  preload: () => Promise<void>;

  // Applies one tree edit under the lock and writes the difference to disk. When the
  // disk refuses, the tree goes back to the last state on disk and the error is rethrown.
  mutate: <T>(edit: TTreeEdit<T>) => Promise<T>;

  // Runs one task at a time together with every mutation. Two clients editing the vault
  // never interleave their tree edits and writes.
  runExclusive: <T>(task: () => Promise<T>) => Promise<T>;

  // Re-reads the disk after outside changes (SYNC-1).
  syncWithDisk: (relativePaths: ReadonlySet<string> | null) => Promise<TDiskSync>;

  readFileSize: (nodeId: string) => Promise<number>;
  readFileVersion: (nodeId: string) => Promise<string | null>;
  readFile: (nodeId: string) => Promise<Uint8Array>;
  // Answers the version of the file after the write.
  writeFile: (nodeId: string, data: Uint8Array) => Promise<string>;

  // Rules of the vault that other services need.

  // The kind of a file, from the extension of its name.
  readFileKind: (name: string) => TFsNodeKind;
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
