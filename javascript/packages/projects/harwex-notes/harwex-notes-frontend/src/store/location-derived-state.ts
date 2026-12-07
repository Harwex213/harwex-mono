import { computed } from "@preact/signals-react";
import type { ReadonlySignal } from "@preact/signals-react";
import type { TFsNode } from "@hw/harwex-notes-protocol";
import type { TDocumentsSlice } from "./documents-slice";
import type { TFsSlice } from "./fs-slice";
import type { TLocationSlice } from "./location-slice";
import type { TTabsSlice } from "./tabs-slice";

// What the v2 page shows. A folder with a null node is the vault root.
type TLocationTarget =
  | { status: "loading" }
  | { status: "error"; message: string }
  | { status: "folder"; node: TFsNode | null; path: string }
  | { status: "file"; node: TFsNode; path: string }
  | { status: "missing"; path: string };

// The vault path of every node: "notes/plan.md", with no leading slash.
const readPathById = (nodes: readonly TFsNode[]): ReadonlyMap<string, string> => {
  const nodeById = new Map(nodes.map((node) => [node.id, node]));
  const pathById = new Map<string, string>();

  const readPath = (node: TFsNode): string => {
    const known = pathById.get(node.id);
    if (known !== undefined) {
      return known;
    }

    const parent = node.parentId === null ? undefined : nodeById.get(node.parentId);
    const nodePath = parent === undefined ? node.name : `${readPath(parent)}/${node.name}`;
    pathById.set(node.id, nodePath);

    return nodePath;
  };

  for (const node of nodes) {
    readPath(node);
  }

  return pathById;
};

const toTarget = (node: TFsNode, path: string): TLocationTarget => {
  if (node.kind === "folder") {
    return { status: "folder", node, path };
  }

  return { status: "file", node, path };
};

const createLocationDerivedState = (
  fs: TFsSlice,
  tabs: TTabsSlice,
  documents: TDocumentsSlice,
  location: TLocationSlice,
  nodeById: ReadonlySignal<ReadonlyMap<string, TFsNode>>
) => {
  const pathById = computed(() => readPathById(fs.nodes.value));

  const nodeByPath = computed(() => {
    const byId = nodeById.value;
    const byPath = new Map<string, TFsNode>();

    for (const [id, nodePath] of pathById.value) {
      const node = byId.get(id);
      if (node !== undefined) {
        byPath.set(nodePath, node);
      }
    }

    return byPath as ReadonlyMap<string, TFsNode>;
  });

  const locationTarget = computed((): TLocationTarget => {
    const path = location.path.value;
    const error = fs.error.value;

    if (error !== null && fs.nodes.value.length === 0) {
      return { status: "error", message: error };
    }

    if (path === null || fs.isLoading.value) {
      return { status: "loading" };
    }

    const nodeId = location.nodeId.value;

    // The node the page opened wins over the path, so a rename or a move keeps the page.
    if (nodeId !== null) {
      const node = nodeById.value.get(nodeId);
      const nodePath = pathById.value.get(nodeId);

      if (node !== undefined && nodePath !== undefined) {
        return toTarget(node, nodePath);
      }

      // A file deleted on disk while it held unsaved changes stays on show (SYNC-5).
      const entry = documents.entryById.value[nodeId];
      if (tabs.activeId.value === nodeId && entry?.status === "ready" && entry.save.state === "deleted") {
        const deletedNode: TFsNode = { id: nodeId, parentId: null, name: entry.save.name, kind: entry.document.kind };

        return { status: "file", node: deletedNode, path };
      }
    }

    if (path === "") {
      return { status: "folder", node: null, path };
    }

    // The backend gives new ids after a restart, so the path finds the node again.
    const node = nodeByPath.value.get(path);
    if (node !== undefined) {
      return toTarget(node, path);
    }

    return { status: "missing", path };
  });

  return {
    pathById,
    nodeByPath,
    locationTarget,
  };
};

export type { TLocationTarget };
export { createLocationDerivedState };
