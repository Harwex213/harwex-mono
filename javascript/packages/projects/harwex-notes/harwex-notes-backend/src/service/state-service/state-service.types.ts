import type { TDbService } from "../db-service/db-service.types.js";
import type { TJsonValue, TTreeState } from "@hw/harwex-notes-protocol";

// UI state that survives a reload, kept apart from the vault content. Every path is
// vault-relative with "/" separators.
type TStateService = {
  // `null` until the tree state is saved for the first time.
  readTreeState: () => TTreeState | null;
  writeTreeState: (state: TTreeState) => void;
  readNodeState: (nodePath: string, key: string) => TJsonValue | null;
  // `null` removes the row.
  writeNodeState: (nodePath: string, key: string, value: TJsonValue | null) => void;
  readSetting: (key: string) => TJsonValue | null;
  readSettings: () => Readonly<Record<string, TJsonValue>>;
  // `null` removes the row.
  writeSetting: (key: string, value: TJsonValue | null) => void;
  // A rename or a move. Rows of `fromPath` and of everything below it move to `toPath`.
  movePath: (fromPath: string, toPath: string) => void;
  // A delete. Rows of `nodePath` and of everything below it go away.
  removePath: (nodePath: string) => void;
  // The same as `movePath` and `removePath`, for a file operation that has already
  // succeeded on disk. UI state is secondary to the content, so a failure here is logged
  // and never turns the operation into an error.
  followPathChange: (fromPath: string, toPath: string) => void;
  followPathRemoval: (nodePath: string) => void;
};

type TStateServiceDeps = {
  dbService: TDbService;
};

export type {
  TStateService,
  TStateServiceDeps,
};
