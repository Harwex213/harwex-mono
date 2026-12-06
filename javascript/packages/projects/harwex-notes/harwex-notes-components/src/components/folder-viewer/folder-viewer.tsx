import "./folder-viewer.css";
import { useMemo, useRef, useState } from "react";
import { NodeIcon } from "../fs-viewer/fs-icons";
import { formatModified, formatSize, readFolderEntries, readFolderPath } from "./folder-rows";
import type { FC, KeyboardEvent } from "react";
import type { TFsNode } from "@hw/harwex-notes-protocol";
import type {
  TFolderEntryStats,
  TFolderSort,
  TFolderSortColumn,
  TFolderViewerProps,
} from "./folder-viewer.types";

// The parent row has no node, so it takes a key no node id can have: ids are never empty.
const PARENT_ROW_KEY = "";

const EMPTY_STATS: ReadonlyMap<string, TFolderEntryStats> = new Map();

const DEFAULT_SORT: TFolderSort = { column: "name", direction: "asc" };

const COLUMN_LABEL: Readonly<Record<TFolderSortColumn, string>> = {
  name: "Name",
  size: "Size",
  modified: "Date Modified",
};

const COLUMNS: readonly TFolderSortColumn[] = ["name", "size", "modified"];

// The focused row is stored with the folder it belongs to. Another folder then starts
// at its first row on the very first render, with no effect to reset it.
type TFocusForFolder = {
  folderId: string | null;
  rowKey: string;
};

const ParentIcon: FC = () => {
  return (
    <svg
      aria-hidden="true"
      className="folder-viewer__icon folder-viewer__icon--parent"
      focusable="false"
      height="14"
      viewBox="0 0 16 16"
      width="14"
    >
      <path
        d="M1.5 4.2h4l1.3 1.6h7.7v7.7H1.5z"
        fill="currentColor"
        fillOpacity="0.3"
        stroke="currentColor"
        strokeWidth="1.2"
      />
      <path
        d="M8 12V7.6M5.8 9.6 8 7.4l2.2 2.2"
        fill="none"
        stroke="currentColor"
        strokeLinecap="round"
        strokeLinejoin="round"
        strokeWidth="1.3"
      />
    </svg>
  );
};

type TSortArrowProps = {
  direction: TFolderSort["direction"];
};

const SortArrow: FC<TSortArrowProps> = ({ direction }) => {
  return (
    <svg aria-hidden="true" className="folder-viewer__sort-arrow" focusable="false" viewBox="0 0 10 10">
      <path
        d={direction === "asc" ? "M2 6.5 5 3.5l3 3" : "M2 3.5 5 6.5l3-3"}
        fill="none"
        stroke="currentColor"
        strokeLinecap="round"
        strokeLinejoin="round"
        strokeWidth="1.4"
      />
    </svg>
  );
};

const joinPath = (rootPath: string, folders: readonly TFsNode[]) => {
  const base = rootPath.endsWith("/") ? rootPath : `${rootPath}/`;

  return `${base}${folders.map((folder) => `${folder.name}/`).join("")}`;
};

const FolderViewer: FC<TFolderViewerProps> = ({
  nodes,
  folderId,
  statsById = EMPTY_STATS,
  rootPath = "/",
  isLoading = false,
  error = null,
  onNavigate,
  registry,
}) => {
  const [sort, setSort] = useState<TFolderSort>(DEFAULT_SORT);
  const [focusForFolder, setFocusForFolder] = useState<TFocusForFolder | null>(null);
  const rowRefs = useRef(new Map<string, HTMLButtonElement>());

  const path = useMemo(() => {
    return readFolderPath(nodes, folderId);
  }, [nodes, folderId]);

  const entries = useMemo(() => {
    return readFolderEntries(nodes, folderId, statsById, sort);
  }, [nodes, folderId, statsById, sort]);

  const parentId = path === null || path.length === 0 ? null : (path[path.length - 1]?.parentId ?? null);
  const hasParentRow = folderId !== null && path !== null;

  const rowKeys = useMemo(() => {
    const keys = entries.map((entry) => entry.id);

    return hasParentRow ? [PARENT_ROW_KEY, ...keys] : keys;
  }, [entries, hasParentRow]);

  // A focused row that left the folder hands the tab stop back to the first row.
  const storedKey = focusForFolder?.folderId === folderId ? focusForFolder.rowKey : null;
  const focusedKey = storedKey !== null && rowKeys.includes(storedKey) ? storedKey : (rowKeys[0] ?? null);

  const openEntry = (entry: TFsNode) => {
    if (entry.kind === "folder") {
      onNavigate(entry.id);

      return;
    }

    registry.openNodeAction(entry.id);
  };

  const openRow = (rowKey: string) => {
    if (rowKey === PARENT_ROW_KEY) {
      onNavigate(parentId);

      return;
    }

    const entry = entries.find((candidate) => candidate.id === rowKey);
    if (entry !== undefined) {
      openEntry(entry);
    }
  };

  const moveFocus = (rowKey: string) => {
    setFocusForFolder({ folderId, rowKey });
    rowRefs.current.get(rowKey)?.focus();
  };

  const onListKeyDown = (event: KeyboardEvent<HTMLTableSectionElement>) => {
    if (event.metaKey || event.ctrlKey) {
      return;
    }

    // Backspace and Alt+ArrowUp go up a level, the way a file manager does.
    if (event.key === "Backspace" || (event.altKey && event.key === "ArrowUp")) {
      if (hasParentRow) {
        event.preventDefault();
        onNavigate(parentId);
      }

      return;
    }

    if (event.altKey || focusedKey === null) {
      return;
    }

    const index = rowKeys.indexOf(focusedKey);
    let nextIndex = index;

    if (event.key === "ArrowDown") {
      nextIndex = Math.min(rowKeys.length - 1, index + 1);
    } else if (event.key === "ArrowUp") {
      nextIndex = Math.max(0, index - 1);
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else if (event.key === "End") {
      nextIndex = rowKeys.length - 1;
    } else {
      return;
    }

    event.preventDefault();

    const nextKey = rowKeys[nextIndex];
    if (nextKey !== undefined) {
      moveFocus(nextKey);
    }
  };

  const toggleSort = (column: TFolderSortColumn) => {
    setSort((current) => {
      if (current.column !== column) {
        return { column, direction: "asc" };
      }

      return { column, direction: current.direction === "asc" ? "desc" : "asc" };
    });
  };

  const registerRow = (rowKey: string) => {
    return (element: HTMLButtonElement | null) => {
      if (element === null) {
        rowRefs.current.delete(rowKey);

        return;
      }

      rowRefs.current.set(rowKey, element);
    };
  };

  const renderTitle = () => {
    if (path === null) {
      return <span>{"Index of "}</span>;
    }

    const isRoot = path.length === 0;

    return (
      <>
        <span>{"Index of "}</span>
        <span className="folder-viewer__path" title={joinPath(rootPath, path)}>
          {isRoot ? (
            <span aria-current="page">{rootPath}</span>
          ) : (
            <button className="folder-viewer__crumb" onClick={() => onNavigate(null)} type="button">
              {rootPath}
            </button>
          )}

          {path.map((folder, index) => {
            const isCurrent = index === path.length - 1;

            return (
              <span className="folder-viewer__segment" key={folder.id}>
                {isCurrent ? (
                  <span aria-current="page">{folder.name}</span>
                ) : (
                  <button className="folder-viewer__crumb" onClick={() => onNavigate(folder.id)} type="button">
                    {folder.name}
                  </button>
                )}
                {"/"}
              </span>
            );
          })}
        </span>
      </>
    );
  };

  const renderBody = () => {
    if (error !== null) {
      return <p className="folder-viewer__message folder-viewer__message--error">{error}</p>;
    }

    if (isLoading) {
      return <p className="folder-viewer__message">{"Loading the folder…"}</p>;
    }

    if (path === null) {
      return (
        <p className="folder-viewer__message folder-viewer__message--error">
          {"This folder is no longer in the vault."}
        </p>
      );
    }

    return (
      <table className="folder-viewer__table">
        <thead>
          <tr>
            {COLUMNS.map((column) => {
              const isSorted = sort.column === column;
              const ariaSort = isSorted ? (sort.direction === "asc" ? "ascending" : "descending") : "none";

              return (
                <th
                  aria-sort={ariaSort}
                  className={`folder-viewer__head folder-viewer__head--${column}`}
                  key={column}
                  scope="col"
                >
                  <button className="folder-viewer__sort" onClick={() => toggleSort(column)} type="button">
                    {COLUMN_LABEL[column]}
                    {isSorted ? <SortArrow direction={sort.direction} /> : null}
                  </button>
                </th>
              );
            })}
          </tr>
        </thead>

        <tbody onKeyDown={onListKeyDown}>
          {hasParentRow ? (
            <tr className="folder-viewer__row folder-viewer__row--parent">
              <td className="folder-viewer__cell folder-viewer__cell--name" colSpan={3}>
                <button
                  className="folder-viewer__link"
                  onClick={() => openRow(PARENT_ROW_KEY)}
                  onFocus={() => setFocusForFolder({ folderId, rowKey: PARENT_ROW_KEY })}
                  ref={registerRow(PARENT_ROW_KEY)}
                  tabIndex={focusedKey === PARENT_ROW_KEY ? 0 : -1}
                  type="button"
                >
                  <ParentIcon />
                  <span className="folder-viewer__name">{"[parent directory]"}</span>
                </button>
              </td>
            </tr>
          ) : null}

          {entries.map((entry) => {
            const stats = statsById.get(entry.id);
            const isFolder = entry.kind === "folder";
            // A folder has no size of its own, so its cell stays blank unless the host knows one.
            const size = stats?.size ?? null;
            const sizeText = size === null ? (isFolder ? "" : "—") : formatSize(size);
            const modifiedAt = stats?.modifiedAt ?? null;

            return (
              <tr className="folder-viewer__row" key={entry.id}>
                <td className="folder-viewer__cell folder-viewer__cell--name">
                  <button
                    className={`folder-viewer__link${isFolder ? " folder-viewer__link--folder" : ""}`}
                    onClick={() => openEntry(entry)}
                    onFocus={() => setFocusForFolder({ folderId, rowKey: entry.id })}
                    ref={registerRow(entry.id)}
                    tabIndex={focusedKey === entry.id ? 0 : -1}
                    title={entry.name}
                    type="button"
                  >
                    <span aria-hidden="true" className="folder-viewer__icon-slot">
                      <NodeIcon kind={entry.kind} />
                    </span>
                    {/* A folder name ends with a slash, so its kind reads without the icon. */}
                    <span className="folder-viewer__name">{isFolder ? `${entry.name}/` : entry.name}</span>
                  </button>
                </td>
                <td className="folder-viewer__cell folder-viewer__cell--size">{sizeText}</td>
                <td className="folder-viewer__cell folder-viewer__cell--modified">
                  {modifiedAt === null ? "—" : formatModified(modifiedAt)}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    );
  };

  const isEmpty = error === null && !isLoading && path !== null && entries.length === 0;

  return (
    <section className="folder-viewer">
      <h1 className="folder-viewer__title">{renderTitle()}</h1>

      {renderBody()}

      {isEmpty ? <p className="folder-viewer__message">{"This folder is empty."}</p> : null}
    </section>
  );
};

export { FolderViewer };
