import type { TDataAccessService } from "../data-access-service/data-access-service.types.js";
import type { TRawService } from "../raw-service/raw-service.types.js";
import type { TStateService } from "../state-service/state-service.types.js";
import type { TCreateNodeInput, TCreateNodeResult, TDocument, TFsNode, TRestoreDocumentInput, TRestoreDocumentResult, TUpdateDocumentResult } from "@hw/harwex-notes-protocol";

// The tree of the vault and the documents in it. A refused operation throws a TRPCError
// with a message that can be shown to the user as is.
type TFsService = {
  fetchTree: () => Promise<readonly TFsNode[]>;
  fetchDocument: (nodeId: string) => Promise<TDocument>;
  // Returns the file version after the save.
  updateDocument: (document: TDocument) => Promise<TUpdateDocumentResult>;
  restoreDocument: (input: TRestoreDocumentInput) => Promise<TRestoreDocumentResult>;
  createNode: (input: TCreateNodeInput) => Promise<TCreateNodeResult>;
  // Rename, move and delete return the whole new tree.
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
