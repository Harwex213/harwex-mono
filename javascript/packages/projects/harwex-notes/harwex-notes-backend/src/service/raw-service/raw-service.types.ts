import type { TDataAccessService } from "../data-access-service/data-access-service.types.js";

type TRawFile = {
  name: string;
  bytes: Uint8Array;
};

type TRawService = {
  // The URL the browser loads a file from. Every load gets a fresh query, so a reload of
  // the document re-renders the file even when the browser holds an older copy (HTML-6).
  buildRawUrl: (nodeId: string) => string;
  // Null when no file of the tree is at the path.
  readRawFile: (rawPath: string) => Promise<TRawFile | null>;
};

type TRawServiceDeps = {
  dataAccessService: TDataAccessService;
};

export type {
  TRawFile,
  TRawService,
  TRawServiceDeps,
};
