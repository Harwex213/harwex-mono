import type { TDataAccessService } from "../data-access-service/data-access-service.types.js";
import type { TRawService } from "../raw-service/raw-service.types.js";
import type { TStateService } from "../state-service/state-service.types.js";
import type { TCreateNodeInput, TCreateNodeResult, TDocument, TFsNode, TRestoreDocumentInput, TRestoreDocumentResult, TUpdateDocumentResult } from "@hw/harwex-notes-protocol";

// The operations of the `fs` router: the tree and the documents in it. A refused
// operation throws a TRPCError with a message the app shows as is.
type TFsService = {
  fetchTree: () => Promise<readonly TFsNode[]>;
  fetchDocument: (nodeId: string) => Promise<TDocument>;
  // Answers the version the file has after the save.
  updateDocument: (document: TDocument) => Promise<TUpdateDocumentResult>;
  restoreDocument: (input: TRestoreDocumentInput) => Promise<TRestoreDocumentResult>;
  createNode: (input: TCreateNodeInput) => Promise<TCreateNodeResult>;
  // Rename, move and delete answer the whole new tree.
  renameNode: (nodeId: string, name: string) => Promise<readonly TFsNode[]>;
  moveNode: (nodeId: string, parentId: string | null) => Promise<readonly TFsNode[]>;
  deleteNode: (nodeId: string) => Promise<readonly TFsNode[]>;
};

type TFsServiceDeps = {
  dataAccessService: TDataAccessService;
  stateService: TStateService;
  rawService: TRawService;
};

export type {
  TFsService,
  TFsServiceDeps,
};
