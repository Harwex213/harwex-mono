import type { TDataAccessService } from "../data-access-service/data-access-service.types.js";
import type { TVaultChange } from "@hw/harwex-notes-protocol";

type TWatchHandle = {
  close: () => void;
};

// `relativePath` is null when the platform did not say which path changed.
type TWatch = (
  vaultPath: string,
  onEvent: (relativePath: string | null) => void,
  onError: (error: Error) => void
) => TWatchHandle;

// Null means "something changed, but not known where": the receiver rescans everything.
type TWatchBatch = ReadonlySet<string> | null;

type TVaultWatcherOptions = {
  vaultPath: string;
  // Paths the tree never lists. Their events are dropped before they start a batch.
  isIgnored: (relativePath: string) => boolean;
  // Batches never overlap: the next one waits until this promise settles.
  onBatch: (batch: TWatchBatch) => Promise<void>;
  quietMs?: number;
  maxWaitMs?: number;
  watch?: TWatch;
};

type TVaultWatcher = {
  close: () => void;
  // Resolves when no batch is collected or running. For tests.
  settle: () => Promise<void>;
};

type TVaultChangeListener = (change: TVaultChange) => void;

// Hands each batch of outside changes to every connected client. A client that connects
// later reads the tree itself, so nothing is kept for it here.
type TVaultChanges = {
  publish: (change: TVaultChange) => void;
  subscribe: (listener: TVaultChangeListener) => () => void;
};

// Keeps every connected client in step with changes made to the vault outside the app
// (SYNC-1): watches the folder, brings the tree in line with the disk and hands the
// result to every subscriber.
type TSyncService = {
  // Starts watching. Does nothing when already started.
  start: () => void;
  close: () => void;
  // Resolves when no batch is collected or running. For tests.
  settle: () => Promise<void>;
  subscribe: (listener: TVaultChangeListener) => () => void;
  // The changes as an async stream, for the tRPC subscription. Ends when `signal` aborts.
  stream: (signal: AbortSignal | undefined) => AsyncGenerator<TVaultChange>;
};

type TSyncServiceDeps = {
  dataAccessService: TDataAccessService;
  quietMs?: number;
  watch?: TWatch;
};

export type {
  TWatchHandle,
  TWatch,
  TWatchBatch,
  TVaultWatcherOptions,
  TVaultWatcher,
  TVaultChangeListener,
  TVaultChanges,
  TSyncService,
  TSyncServiceDeps,
};
