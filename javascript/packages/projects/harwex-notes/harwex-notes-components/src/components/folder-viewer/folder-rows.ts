import type { TFsNode } from "@hw/harwex-notes-protocol";
import type { TFolderEntryStats, TFolderSort } from "./folder-viewer.types";

const SIZE_UNITS: readonly string[] = ["B", "kB", "MB", "GB", "TB"];
// Chrome's listing counts sizes in powers of 1000, so the viewer does the same.
const SIZE_STEP = 1000;

const NAME_COLLATOR = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

const DATE_FORMAT = new Intl.DateTimeFormat(undefined, {
  dateStyle: "short",
  timeStyle: "medium",
});

// The folders from the root down to folderId, both ends included. An empty list means
// the root. A folderId missing from the nodes gives null.
const readFolderPath = (
  nodes: readonly TFsNode[],
  folderId: string | null
): readonly TFsNode[] | null => {
  if (folderId === null) {
    return [];
  }

  const nodeById = new Map(nodes.map((node) => [node.id, node]));
  const path: TFsNode[] = [];
  let currentId: string | null = folderId;

  while (currentId !== null) {
    const node = nodeById.get(currentId);
    if (node === undefined || node.kind !== "folder") {
      return null;
    }

    // A cycle in broken data would loop forever, so a repeated folder ends the walk.
    if (path.includes(node)) {
      return null;
    }

    path.unshift(node);
    currentId = node.parentId;
  }

  return path;
};

const compareNames = (left: TFsNode, right: TFsNode) => {
  return NAME_COLLATOR.compare(left.name, right.name);
};

// An unknown value sorts after every known one, in both directions.
const compareKnown = (left: number | null, right: number | null, sign: number) => {
  if (left === null && right === null) {
    return 0;
  }

  if (left === null) {
    return 1;
  }

  if (right === null) {
    return -1;
  }

  return (left - right) * sign;
};

// Folders come first, the way Chrome lists a directory. Inside each group the chosen
// column decides, and the name breaks a tie.
const readFolderEntries = (
  nodes: readonly TFsNode[],
  folderId: string | null,
  statsById: ReadonlyMap<string, TFolderEntryStats>,
  sort: TFolderSort
): readonly TFsNode[] => {
  const sign = sort.direction === "asc" ? 1 : -1;

  const children = nodes.filter((node) => {
    return node.parentId === folderId;
  });

  return children.sort((left, right) => {
    const isLeftFolder = left.kind === "folder";
    const isRightFolder = right.kind === "folder";

    if (isLeftFolder !== isRightFolder) {
      return isLeftFolder ? -1 : 1;
    }

    const leftStats = statsById.get(left.id);
    const rightStats = statsById.get(right.id);

    let order = 0;

    if (sort.column === "size") {
      order = compareKnown(leftStats?.size ?? null, rightStats?.size ?? null, sign);
    } else if (sort.column === "modified") {
      order = compareKnown(leftStats?.modifiedAt ?? null, rightStats?.modifiedAt ?? null, sign);
    } else {
      order = compareNames(left, right) * sign;
    }

    if (order !== 0) {
      return order;
    }

    return compareNames(left, right);
  });
};

const formatSize = (size: number) => {
  if (size < SIZE_STEP) {
    return `${size} B`;
  }

  let value = size;
  let unitIndex = 0;

  while (value >= SIZE_STEP && unitIndex < SIZE_UNITS.length - 1) {
    value /= SIZE_STEP;
    unitIndex += 1;
  }

  return `${value.toFixed(1)} ${SIZE_UNITS[unitIndex]}`;
};

const formatModified = (modifiedAt: number) => {
  return DATE_FORMAT.format(new Date(modifiedAt));
};

export { formatModified, formatSize, readFolderEntries, readFolderPath };
