import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { TRPCError } from "@trpc/server";
import type { TFsNode } from "@hw/harwex-notes-protocol";
import { SAMPLE_VAULT } from "../../sample-vault/sample-vault.js";
import { createTestContainer } from "../../di/test-container.js";
import { MAX_DOCUMENT_BYTES } from "./fs-service.js";
import type { TContext } from "../../core/trpc.js";
import type { TTestContainer, TTestDisk } from "../../di/test-container.js";
import type { TVaultService } from "../vault-service/vault-service.types.js";

let container: TTestContainer;
let ctx: TContext;
// The vault service the app writes through, with the helpers that look at the disk. A
// test replaces a vault method to make the disk fail.
let disk: TVaultService & TTestDisk;

const byPath = (nodes: readonly TFsNode[], relativePath: string): TFsNode => {
  let parentId: string | null = null;
  let found: TFsNode | undefined;

  for (const segment of relativePath.split("/")) {
    const parentOfSegment: string | null = parentId;
    found = nodes.find((node) => node.parentId === parentOfSegment && node.name === segment);
    assert.ok(found, `"${relativePath}" is missing from the tree at "${segment}"`);
    parentId = found.id;
  }

  return found as TFsNode;
};

const rejectsWith = async (task: Promise<unknown>, code: TRPCError["code"], fragment: string) => {
  await assert.rejects(task, (error: unknown) => {
    assert.ok(error instanceof TRPCError, `expected a TRPCError, got ${String(error)}`);
    assert.equal(error.code, code);
    assert.match(error.message, new RegExp(fragment));

    return true;
  });
};

beforeEach(async () => {
  container = await createTestContainer(SAMPLE_VAULT);
  ctx = container.services;
  disk = Object.assign(ctx.vaultService, container.disk);
});

afterEach(() => {
  container.dispose();
});

describe("fetchTree", () => {
  it("lists every entry nested as on disk, except generated folders", async () => {
    const nodes = await ctx.fsService.fetchTree();

    byPath(nodes, "Projects/harwex-notes/notes/deep/readme.markdown");
    byPath(nodes, "Inbox/empty");
    byPath(nodes, "archive.zip");

    assert.equal(nodes.some((node) => node.name === "node_modules"), false);
    assert.equal(nodes.some((node) => node.name === ".git"), false);
  });

  it("derives the kind from the extension without regard to case", async () => {
    const nodes = await ctx.fsService.fetchTree();

    assert.equal(byPath(nodes, "Projects/harwex-notes/overview.md").kind, "markdown");
    assert.equal(byPath(nodes, "Projects/harwex-notes/notes/deep/readme.markdown").kind, "markdown");
    assert.equal(byPath(nodes, "Projects/harwex-notes/architecture.excalidraw").kind, "excalidraw");
    assert.equal(byPath(nodes, "Projects/harwex-notes/notes/todo.txt").kind, "text");
    assert.equal(byPath(nodes, "Inbox/empty").kind, "folder");
    assert.equal(byPath(nodes, "archive.zip").kind, "file");
    assert.equal(byPath(nodes, "index.html").kind, "html");
    assert.equal(byPath(nodes, "Media/blocks.png").kind, "image");
    assert.equal(byPath(nodes, "Media/site/style.css").kind, "file");
  });
});

describe("fetchDocument", () => {
  it("returns markdown text as it is on disk", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Journal/2026-08-26.md");
    const document = await ctx.fsService.fetchDocument(node.id);

    assert.deepEqual(document, { kind: "markdown", nodeId: node.id, version: document.version, text: "Read the spec twice.\n" });
    assert.equal(typeof document.version, "string");
  });

  it("returns plain text as it is on disk, line endings included", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes/notes/todo.txt");
    const document = await ctx.fsService.fetchDocument(node.id);

    assert.deepEqual(document, { kind: "text", nodeId: node.id, version: document.version, text: "- wire the real vault\r\n- search\r\n" });
  });

  it("returns the elements and files of a drawing", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes/architecture.excalidraw");
    const document = await ctx.fsService.fetchDocument(node.id);

    assert.equal(document.kind, "excalidraw");
    if (document.kind === "excalidraw") {
      assert.equal(document.scene.elements.length, 1);
      assert.equal(document.scene.elements[0]?.["text"], "vault -> tree -> tabs");
      assert.deepEqual(document.scene.files, {});
    }
  });

  it("refuses a drawing that does not parse, naming the reason", async () => {
    const node = byPath(ctx.dataAccessService.tree, "broken.excalidraw");

    await rejectsWith(ctx.fsService.fetchDocument(node.id), "BAD_REQUEST", "not a valid drawing");
  });

  it("refuses an unsupported file", async () => {
    const node = byPath(ctx.dataAccessService.tree, "archive.zip");

    await rejectsWith(ctx.fsService.fetchDocument(node.id), "BAD_REQUEST", "not a supported extension");
  });

  it("refuses a file that is not text", async () => {
    const created = await ctx.fsService.createNode({ parentId: null, name: "binary.md", kind: "markdown" });
    await disk.writeFile(disk.absolute("binary.md"), new Uint8Array([0x89, 0x50, 0x00, 0x47]));

    await rejectsWith(ctx.fsService.fetchDocument(created.node.id), "BAD_REQUEST", "not a text file");
  });

  it("refuses a file larger than the limit", async () => {
    const created = await ctx.fsService.createNode({ parentId: null, name: "huge.md", kind: "markdown" });
    await disk.writeFile(disk.absolute("huge.md"), new Uint8Array(MAX_DOCUMENT_BYTES + 1));

    await rejectsWith(ctx.fsService.fetchDocument(created.node.id), "BAD_REQUEST", "MB");
  });

  it("reports an unknown node as not found", async () => {
    await rejectsWith(ctx.fsService.fetchDocument("missing"), "NOT_FOUND", "No node");
  });
});

describe("updateDocument", () => {
  it("writes markdown text to disk as it is", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Journal/2026-08-26.md");

    const { version } = await ctx.fsService.updateDocument({ kind: "markdown", nodeId: node.id, text: "Read it once.\n" });

    assert.equal(disk.readText("Journal/2026-08-26.md"), "Read it once.\n");
    assert.deepEqual(await ctx.fsService.fetchDocument(node.id), { kind: "markdown", nodeId: node.id, version, text: "Read it once.\n" });
  });

  it("writes plain text to disk as it is", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes/notes/todo.txt");

    await ctx.fsService.updateDocument({ kind: "text", nodeId: node.id, text: "a\r\nb" });

    assert.equal(disk.readText("Projects/harwex-notes/notes/todo.txt"), "a\r\nb");
  });

  it("replaces the elements of a drawing and keeps the rest of the file", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes/architecture.excalidraw");
    const before = JSON.parse(disk.readText("Projects/harwex-notes/architecture.excalidraw") ?? "") as Record<string, unknown>;
    const elements = [{ id: "a", type: "rectangle" }, { id: "b", type: "text", text: "hi" }];

    await ctx.fsService.updateDocument({ kind: "excalidraw", nodeId: node.id, scene: { elements, files: { f1: { id: "f1" } } } });

    const after = JSON.parse(disk.readText("Projects/harwex-notes/architecture.excalidraw") ?? "") as Record<string, unknown>;
    assert.equal(after["type"], "excalidraw");
    assert.deepEqual(after["appState"], before["appState"]);
    assert.deepEqual(after["elements"], elements);
    assert.deepEqual(after["files"], { f1: { id: "f1" } });
  });

  it("merges the scene style into the file's appState and reads it back", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes/architecture.excalidraw");
    const before = JSON.parse(disk.readText("Projects/harwex-notes/architecture.excalidraw") ?? "") as Record<string, unknown>;
    const appState = { currentItemStrokeColor: "#e03131", currentItemFontSize: 28, scrollX: 500 };

    await ctx.fsService.updateDocument({
      kind: "excalidraw",
      nodeId: node.id,
      scene: { elements: [], files: {}, appState: appState as Record<string, unknown> },
    });

    const after = JSON.parse(disk.readText("Projects/harwex-notes/architecture.excalidraw") ?? "") as Record<string, unknown>;
    const afterAppState = after["appState"] as Record<string, unknown>;
    assert.equal(afterAppState["currentItemStrokeColor"], "#e03131");
    assert.equal(afterAppState["currentItemFontSize"], 28);
    // The viewport is not style, so it never reaches the file (EX-8).
    assert.equal(afterAppState["scrollX"], (before["appState"] as Record<string, unknown> | undefined)?.["scrollX"]);

    const document = await ctx.fsService.fetchDocument(node.id);
    assert.equal(document.kind, "excalidraw");
    if (document.kind === "excalidraw") {
      assert.equal(document.scene.appState?.currentItemStrokeColor, "#e03131");
      assert.equal(document.scene.appState?.currentItemFontSize, 28);
    }
  });

  it("rewrites a drawing that did not parse into a valid one", async () => {
    const node = byPath(ctx.dataAccessService.tree, "broken.excalidraw");

    await ctx.fsService.updateDocument({ kind: "excalidraw", nodeId: node.id, scene: { elements: [], files: {} } });

    const document = await ctx.fsService.fetchDocument(node.id);
    assert.equal(document.kind, "excalidraw");
  });

  it("refuses a document whose kind does not match the node", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Journal/2026-08-26.md");

    await rejectsWith(
      ctx.fsService.updateDocument({ kind: "excalidraw", nodeId: node.id, scene: { elements: [], files: {} } }),
      "BAD_REQUEST",
      "not a excalidraw document"
    );
    assert.equal(disk.readText("Journal/2026-08-26.md"), "Read the spec twice.\n");
  });

  it("refuses a document larger than the limit", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Journal/2026-08-26.md");

    await rejectsWith(
      ctx.fsService.updateDocument({ kind: "markdown", nodeId: node.id, text: "x".repeat(MAX_DOCUMENT_BYTES + 1) }),
      "BAD_REQUEST",
      "MB"
    );
  });

  it("reports an unknown node as not found", async () => {
    await rejectsWith(ctx.fsService.updateDocument({ kind: "markdown", nodeId: "missing", text: "" }), "NOT_FOUND", "No node");
  });

  it("reports a disk failure with the system reason", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Journal/2026-08-26.md");
    disk.writeFile = async () => {
      throw new Error("ENOSPC: no space left on device");
    };

    await rejectsWith(
      ctx.fsService.updateDocument({ kind: "markdown", nodeId: node.id, text: "more" }),
      "INTERNAL_SERVER_ERROR",
      "ENOSPC"
    );
  });
});

describe("createNode", () => {
  it("creates a markdown file on disk inside the chosen folder", async () => {
    const journal = byPath(ctx.dataAccessService.tree, "Journal");
    const { node, nodes } = await ctx.fsService.createNode({ parentId: journal.id, name: " note.md ", kind: "markdown" });

    assert.equal(node.name, "note.md");
    assert.equal(node.kind, "markdown");
    assert.equal(node.parentId, journal.id);
    assert.ok(nodes.includes(node));
    assert.equal(disk.readText("Journal/note.md"), "");
  });

  it("creates a drawing that excalidraw.com can open", async () => {
    const { node } = await ctx.fsService.createNode({ parentId: null, name: "sketch.excalidraw", kind: "excalidraw" });

    const parsed = JSON.parse(disk.readText("sketch.excalidraw") ?? "") as Record<string, unknown>;
    assert.equal(parsed["type"], "excalidraw");
    assert.deepEqual(parsed["elements"], []);

    const document = await ctx.fsService.fetchDocument(node.id);
    assert.equal(document.kind, "excalidraw");
  });

  it("gives a new drawing the default style the user chose", async () => {
    ctx.stateService.writeSetting("excalidraw.defaultStyle", { currentItemStrokeColor: "#1971c2", bogus: 1 });

    await ctx.fsService.createNode({ parentId: null, name: "styled.excalidraw", kind: "excalidraw" });

    const parsed = JSON.parse(disk.readText("styled.excalidraw") ?? "") as Record<string, unknown>;
    const appState = parsed["appState"] as Record<string, unknown>;
    assert.equal(appState["currentItemStrokeColor"], "#1971c2");
    assert.equal(appState["currentItemArrowType"], "elbow");
    assert.equal(appState["bogus"], undefined);
  });

  it("creates a folder at the root when no parent is given", async () => {
    const { node } = await ctx.fsService.createNode({ parentId: null, name: "Ideas", kind: "folder" });

    assert.equal(node.parentId, null);
    assert.equal(node.kind, "folder");
    assert.equal(disk.exists("Ideas"), true);
  });

  it("refuses a file with no extension and writes nothing", async () => {
    const before = disk.listPaths();

    await rejectsWith(
      ctx.fsService.createNode({ parentId: null, name: "note", kind: "markdown" }),
      "BAD_REQUEST",
      "no extension"
    );

    assert.deepEqual(disk.listPaths(), before);
  });

  it("refuses an unsupported extension", async () => {
    await rejectsWith(
      ctx.fsService.createNode({ parentId: null, name: "note.bak", kind: "file" }),
      "BAD_REQUEST",
      "not a supported extension"
    );
  });

  it("refuses a name already taken in the folder, ignoring case", async () => {
    await rejectsWith(
      ctx.fsService.createNode({ parentId: null, name: "INDEX.html", kind: "file" }),
      "BAD_REQUEST",
      "already exists"
    );
  });

  it("refuses a name that would escape the folder", async () => {
    await rejectsWith(
      ctx.fsService.createNode({ parentId: null, name: "../evil.md", kind: "markdown" }),
      "BAD_REQUEST",
      "not a valid name"
    );
  });

  it("refuses a parent that is a file", async () => {
    const file = byPath(ctx.dataAccessService.tree, "index.html");

    await rejectsWith(
      ctx.fsService.createNode({ parentId: file.id, name: "a.md", kind: "markdown" }),
      "BAD_REQUEST",
      "not a folder"
    );
  });
});

describe("renameNode", () => {
  it("renames a file on disk and keeps its id", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Inbox/reading-list.md");
    const nodes = await ctx.fsService.renameNode(node.id, "books.md");

    const renamed = nodes.find((candidate) => candidate.id === node.id);
    assert.equal(renamed?.name, "books.md");
    assert.equal(disk.exists("Inbox/books.md"), true);
    assert.equal(disk.exists("Inbox/reading-list.md"), false);
  });

  it("renames a folder and keeps everything inside it", async () => {
    const folder = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes");
    const child = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes/notes/deep/readme.markdown");

    const nodes = await ctx.fsService.renameNode(folder.id, "notes-app");

    assert.equal(disk.readText("Projects/notes-app/notes/deep/readme.markdown"), "Three levels down.\n");
    assert.equal(disk.exists("Projects/harwex-notes"), false);
    assert.ok(nodes.some((candidate) => candidate.id === child.id));

    const document = await ctx.fsService.fetchDocument(child.id);
    assert.equal(document.kind, "markdown");
  });

  it("changes the kind when the extension changes", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Inbox/reading-list.md");
    const nodes = await ctx.fsService.renameNode(node.id, "reading-list.excalidraw");

    assert.equal(nodes.find((candidate) => candidate.id === node.id)?.kind, "excalidraw");
  });

  it("refuses to leave a supported file unsupported", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Inbox/reading-list.md");

    await rejectsWith(ctx.fsService.renameNode(node.id, "reading-list.bak"), "BAD_REQUEST", "not a supported extension");
    assert.equal(disk.exists("Inbox/reading-list.md"), true);
  });

  it("renames an unsupported file freely", async () => {
    const node = byPath(ctx.dataAccessService.tree, "archive.zip");
    await ctx.fsService.renameNode(node.id, "archive.tar");

    assert.equal(disk.exists("archive.tar"), true);
  });

  it("refuses a name already taken by a sibling", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Journal/2026-08-24.md");

    await rejectsWith(ctx.fsService.renameNode(node.id, "2026-08-26.md"), "BAD_REQUEST", "already exists");
  });
});

describe("moveNode", () => {
  it("moves a file into another folder", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Inbox/reading-list.md");
    const journal = byPath(ctx.dataAccessService.tree, "Journal");

    const nodes = await ctx.fsService.moveNode(node.id, journal.id);

    assert.equal(nodes.find((candidate) => candidate.id === node.id)?.parentId, journal.id);
    assert.equal(disk.exists("Journal/reading-list.md"), true);
    assert.equal(disk.exists("Inbox/reading-list.md"), false);
  });

  it("moves a folder with everything inside it to the root", async () => {
    const folder = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes/notes");

    await ctx.fsService.moveNode(folder.id, null);

    assert.equal(disk.readText("notes/deep/readme.markdown"), "Three levels down.\n");
    assert.equal(disk.exists("Projects/harwex-notes/notes"), false);
  });

  it("does nothing when moved onto its own folder", async () => {
    const node = byPath(ctx.dataAccessService.tree, "Inbox/reading-list.md");
    const inbox = byPath(ctx.dataAccessService.tree, "Inbox");
    const before = disk.listPaths();

    await ctx.fsService.moveNode(node.id, inbox.id);

    assert.deepEqual(disk.listPaths(), before);
  });

  it("refuses to move a folder into itself or its child", async () => {
    const projects = byPath(ctx.dataAccessService.tree, "Projects");
    const child = byPath(ctx.dataAccessService.tree, "Projects/harwex-notes/notes");

    await rejectsWith(ctx.fsService.moveNode(projects.id, projects.id), "BAD_REQUEST", "inside itself");
    await rejectsWith(ctx.fsService.moveNode(projects.id, child.id), "BAD_REQUEST", "inside itself");
  });

  it("refuses a move into a folder that already holds that name", async () => {
    const { node } = await ctx.fsService.createNode({ parentId: null, name: "reading-list.md", kind: "markdown" });
    const inbox = byPath(ctx.dataAccessService.tree, "Inbox");

    await rejectsWith(ctx.fsService.moveNode(node.id, inbox.id), "BAD_REQUEST", "already exists");
    assert.equal(disk.exists("reading-list.md"), true);
  });
});

describe("deleteNode", () => {
  it("deletes a file from disk and from the tree", async () => {
    const node = byPath(ctx.dataAccessService.tree, "old-page.htm");
    const nodes = await ctx.fsService.deleteNode(node.id);

    assert.equal(nodes.some((candidate) => candidate.id === node.id), false);
    assert.equal(disk.exists("old-page.htm"), false);
  });

  it("deletes a folder with everything inside it", async () => {
    const folder = byPath(ctx.dataAccessService.tree, "Projects");
    const nodes = await ctx.fsService.deleteNode(folder.id);

    assert.equal(nodes.some((candidate) => candidate.name === "overview.md"), false);
    assert.equal(disk.listPaths().some((entry) => entry.startsWith("Projects")), false);
  });
});

describe("disk failures", () => {
  it("reports the system reason and changes nothing in the tree", async () => {
    const node = byPath(ctx.dataAccessService.tree, "old-page.htm");
    const before = await ctx.fsService.fetchTree();

    disk.rename = async () => {
      throw new Error("EACCES: permission denied");
    };

    await rejectsWith(ctx.fsService.renameNode(node.id, "page.htm"), "INTERNAL_SERVER_ERROR", "EACCES");
    assert.deepEqual(await ctx.fsService.fetchTree(), before);
    assert.equal(disk.exists("old-page.htm"), true);
  });

  it("serialises concurrent mutations", async () => {
    const results = await Promise.all([
      ctx.fsService.createNode({ parentId: null, name: "a.md", kind: "markdown" }),
      ctx.fsService.createNode({ parentId: null, name: "b.md", kind: "markdown" }),
      ctx.fsService.createNode({ parentId: null, name: "c.md", kind: "markdown" }),
    ]);

    const nodes = await ctx.fsService.fetchTree();
    for (const { node } of results) {
      assert.ok(nodes.some((candidate) => candidate.id === node.id));
      assert.equal(disk.exists(node.name), true);
    }
  });
});
