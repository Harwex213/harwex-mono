import type { TFsNode, TOpenNodeAction } from "@hw/harwex-notes-protocol";

// What the listing shows next to a name. Null means the host does not know the value,
// and the cell shows a dash.
type TFolderEntryStats = {
  // The file size in bytes.
  size: number | null;
  // The last change, in milliseconds since the epoch.
  modifiedAt: number | null;
};

type TFolderSortColumn = "name" | "size" | "modified";

type TFolderSortDirection = "asc" | "desc";

type TFolderSort = {
  column: TFolderSortColumn;
  direction: TFolderSortDirection;
};

type TFolderViewerRegistrySlice = {
  openNodeAction: TOpenNodeAction;
};

type TFolderViewerProps = {
  nodes: readonly TFsNode[];
  // The folder on show. Null is the vault root.
  folderId: string | null;
  // Size and change time per node id. A node with no entry shows dashes.
  statsById?: ReadonlyMap<string, TFolderEntryStats>;
  // The vault root as the title spells it, such as "/" or "/Users/me/vault/".
  rootPath?: string;
  // The first tree read is on its way.
  isLoading?: boolean;
  error?: string | null;
  // Shows another folder in this view: a subfolder, the parent or a segment of the path.
  // Null is the vault root. Which folder a tab shows is the host's decision.
  onNavigate: (folderId: string | null) => void;
  registry: TFolderViewerRegistrySlice;
};

export type {
  TFolderEntryStats,
  TFolderSort,
  TFolderSortColumn,
  TFolderSortDirection,
  TFolderViewerProps,
  TFolderViewerRegistrySlice,
};
