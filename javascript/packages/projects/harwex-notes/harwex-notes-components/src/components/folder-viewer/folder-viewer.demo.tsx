import { signal } from "@preact/signals-react";
import { useSignals } from "@preact/signals-react/runtime";
import { FolderViewer } from "./folder-viewer";
import type { CSSProperties } from "react";
import type { TFsNode } from "@hw/harwex-notes-protocol";
import type { TFolderEntryStats, TFolderViewerRegistrySlice } from "./folder-viewer.types";
import type { TDemo } from "../../../dev/demo";

type TBodyMode = "ready" | "loading" | "error";

const NODES: readonly TFsNode[] = [
  { id: "docs", parentId: null, name: "docs", kind: "folder" },
  { id: "empty", parentId: null, name: "empty", kind: "folder" },
  { id: "readme", parentId: null, name: "readme.md", kind: "markdown" },
  { id: "docs/betslip", parentId: "docs", name: "betslip-wireframe.html", kind: "html" },
  { id: "docs/recorder", parentId: "docs", name: "mock-recorder-data-flow.html", kind: "html" },
  { id: "docs/deps", parentId: "docs", name: "sb-store-feed-dependencies.html", kind: "html" },
  { id: "docs/arch", parentId: "docs", name: "architecture.excalidraw", kind: "excalidraw" },
  { id: "docs/logo", parentId: "docs", name: "logo.png", kind: "image" },
  { id: "docs/notes", parentId: "docs", name: "notes.txt", kind: "text" },
  { id: "docs/blob", parentId: "docs", name: "dump.bin", kind: "file" },
  {
    id: "docs/long",
    parentId: "docs",
    name: "a-rather-long-file-name-that-keeps-going-until-the-column-has-to-cut-it.md",
    kind: "markdown",
  },
  { id: "docs/2026", parentId: "docs", name: "2026", kind: "folder" },
  { id: "docs/2026/11", parentId: "docs/2026", name: "11", kind: "folder" },
  { id: "docs/2026/11/day-2", parentId: "docs/2026/11", name: "day-2.md", kind: "markdown" },
  { id: "docs/2026/11/day-10", parentId: "docs/2026/11", name: "day-10.md", kind: "markdown" },
];

const at = (iso: string) => {
  return new Date(iso).getTime();
};

// Folders and docs/blob have no stats on purpose: the cells show their blank and dash.
const STATS: ReadonlyMap<string, TFolderEntryStats> = new Map([
  ["readme", { size: 812, modifiedAt: at("2026-10-02T09:12:00") }],
  ["docs/betslip", { size: 31_400, modifiedAt: at("2026-11-05T13:38:22") }],
  ["docs/recorder", { size: 8_200, modifiedAt: at("2026-11-20T10:58:15") }],
  ["docs/deps", { size: 21_500, modifiedAt: at("2026-11-20T11:30:37") }],
  ["docs/arch", { size: 1_284_000, modifiedAt: at("2026-09-14T18:02:41") }],
  ["docs/logo", { size: 4_812_345, modifiedAt: null }],
  ["docs/notes", { size: 0, modifiedAt: at("2026-12-01T08:00:00") }],
  ["docs/long", { size: 2_048, modifiedAt: at("2026-12-04T22:45:10") }],
  ["docs/2026/11/day-2", { size: 640, modifiedAt: at("2026-11-02T07:30:00") }],
  ["docs/2026/11/day-10", { size: 1_120, modifiedAt: at("2026-11-10T07:30:00") }],
]);

const ROOT_PATH = "/Users/me/Projects/mono-docs/";

// The host's dark palette, scoped to the demo frame so the playground itself stays light.
const DARK_TOKENS: CSSProperties = {
  "--color-canvas": "#17181a",
  "--color-surface": "#1e2023",
  "--color-surface-sunken": "#24272b",
  "--color-border": "#32353a",
  "--color-border-strong": "#4a4e55",
  "--color-text": "#e6e5e1",
  "--color-text-muted": "#9fa0a2",
  "--color-text-faint": "#74767a",
  "--color-accent": "#7fb0e8",
  "--color-accent-subtle": "#24303d",
  "--color-danger": "#e08b80",
  "--color-kind-folder": "#e0b45f",
  "--color-kind-markdown": "#7fb0e8",
  "--color-kind-sketch": "#b193ea",
} as CSSProperties;

// A stand-in for the host store: the folder each view shows and the files the reader opened.
const folderId = signal<string | null>("docs");
const narrowFolderId = signal<string | null>("docs");
const bodyMode = signal<TBodyMode>("ready");
const theme = signal<"light" | "dark">("light");
const log = signal<readonly string[]>([]);

const report = (line: string) => {
  log.value = [line, ...log.peek()].slice(0, 8);
};

const registry: TFolderViewerRegistrySlice = {
  openNodeAction: (nodeId) => {
    report(`openNodeAction ${nodeId}`);
  },
};

const navigate = (nextFolderId: string | null) => {
  folderId.value = nextFolderId;
  report(`navigate ${nextFolderId ?? "(root)"}`);
};

const navigateNarrow = (nextFolderId: string | null) => {
  narrowFolderId.value = nextFolderId;
  report(`narrow: navigate ${nextFolderId ?? "(root)"}`);
};

const reset = () => {
  folderId.value = "docs";
  narrowFolderId.value = "docs";
  bodyMode.value = "ready";
  log.value = [];
};

const Demo = () => {
  useSignals();

  const frameStyle: CSSProperties = {
    ...(theme.value === "dark" ? DARK_TOKENS : {}),
    display: "flex",
    flexDirection: "column",
    gap: 16,
    padding: 16,
    background: "var(--color-canvas, #f6f6f4)",
    color: "var(--color-text, #1d1c1a)",
    border: "1px solid var(--color-border, #d9d7d1)",
    borderRadius: 8,
  };

  const paneStyle: CSSProperties = {
    height: 360,
    border: "1px solid var(--color-border, #d9d7d1)",
    borderRadius: 6,
    overflow: "hidden",
  };

  const controlStyle: CSSProperties = { display: "flex", gap: 6, alignItems: "center" };

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
      <div style={{ display: "flex", gap: 12, alignItems: "center", flexWrap: "wrap" }}>
        <label style={controlStyle}>
          {"Theme"}
          <select
            onChange={(event) => {
              theme.value = event.target.value as typeof theme.value;
            }}
            value={theme.value}
          >
            <option value="light">{"light"}</option>
            <option value="dark">{"dark"}</option>
          </select>
        </label>

        <label style={controlStyle}>
          {"State"}
          <select
            onChange={(event) => {
              bodyMode.value = event.target.value as TBodyMode;
            }}
            value={bodyMode.value}
          >
            <option value="ready">{"ready"}</option>
            <option value="loading">{"loading"}</option>
            <option value="error">{"error"}</option>
          </select>
        </label>

        <button onClick={() => navigate("empty")} type="button">
          {"Show the empty folder"}
        </button>

        <button onClick={() => navigate("gone")} type="button">
          {"Show a missing folder"}
        </button>

        <button onClick={reset} type="button">
          {"Reset"}
        </button>

        <span>{"Click opens · arrows move · Enter opens · Backspace goes up · headers sort"}</span>
      </div>

      <div style={frameStyle}>
        <div style={paneStyle}>
          <FolderViewer
            error={bodyMode.value === "error" ? "The vault cannot be read: permission denied." : null}
            folderId={folderId.value}
            isLoading={bodyMode.value === "loading"}
            nodes={NODES}
            onNavigate={navigate}
            registry={registry}
            rootPath={ROOT_PATH}
            statsById={STATS}
          />
        </div>

        <div style={{ ...paneStyle, width: 320 }}>
          <FolderViewer
            folderId={narrowFolderId.value}
            nodes={NODES}
            onNavigate={navigateNarrow}
            registry={registry}
            statsById={STATS}
          />
        </div>
      </div>

      <pre style={{ margin: 0, fontSize: 12, opacity: 0.8 }}>
        {[`folder: ${folderId.value ?? "(root)"}`, "", ...log.value].join("\n")}
      </pre>
    </div>
  );
};

const demo: TDemo = {
  title: "Folder viewer",
  component: Demo,
};

export default demo;
