import assert from "node:assert/strict";
import fs from "node:fs/promises";
import path from "node:path";
import { afterEach, beforeEach, describe, it } from "node:test";
import { TRPCError } from "@trpc/server";
import type { TFsNode, TVaultChange } from "@hw/harwex-notes-protocol";
import { createTestContainer } from "../../di/test-container.js";
import type { TContext } from "../../core/trpc.js";
import type { TTestContainer } from "../../di/test-container.js";
import type { TVaultSeed } from "../../sample-vault/sample-vault.js";

const QUIET_MS = 60;
// Real file system events arrive with some delay (FSEvents on macOS batches them).
const EVENT_TIMEOUT_MS = 4000;
// How long a test waits to be sure that nothing is published.
const SILENCE_MS = 700;

const wait = (ms: number) => new Promise<void>((resolve) => {
  setTimeout(resolve, ms);
});

const readPathById = (nodes: readonly TFsNode[]): Map<string, string> => {
  const byId = new Map(nodes.map((node) => [node.id, node]));
  const pathById = new Map<string, string>();

  for (const node of nodes) {
    const segments: string[] = [];
    let current: TFsNode | undefined = node;

    while (current !== undefined) {
      segments.unshift(current.name);
      current = current.parentId === null ? undefined : byId.get(current.parentId);
    }

    pathById.set(node.id, segments.join("/"));
  }

  return pathById;
};

const findId = (nodes: readonly TFsNode[], relativePath: string): string | undefined => {
  for (const [id, nodePath] of readPathById(nodes)) {
    if (nodePath === relativePath) {
      return id;
    }
  }

  return undefined;
};

describe("applyDiskChanges", () => {
  const opened: TTestContainer[] = [];

  // A vault filled from `seed`. The watcher is not started: each test calls applyDiskChanges
  // itself with the paths a watcher would report.
  const openVault = async (seed: TVaultSeed) => {
    const container = await createTestContainer(seed);
    opened.push(container);

    const writeText = async (relativePath: string, text: string) => {
      await fs.writeFile(container.disk.absolute(relativePath), text);
    };

    const remove = async (relativePath: string) => {
      await fs.rm(container.disk.absolute(relativePath), { recursive: true });
    };

    return { ctx: container.services as TContext, disk: container.disk, writeText, remove };
  };

  afterEach(() => {
    for (const container of opened.splice(0)) {
      container.dispose();
    }
  });

  it("keeps the id of every entry whose path did not change", async () => {
    const { ctx, writeText, remove } = await openVault({ "a.md": "a", "notes/b.md": "b" });
    const before = [...ctx.dataAccessService.tree];

    await writeText("notes/c.md", "c");
    await remove("a.md");

    const { nodes } = await ctx.dataAccessService.applyDiskChanges(new Set(["a.md", path.join("notes", "c.md")]));

    assert.ok(nodes !== null);
    assert.equal(findId(nodes, "notes"), findId(before, "notes"));
    assert.equal(findId(nodes, "notes/b.md"), findId(before, "notes/b.md"));
    assert.equal(findId(nodes, "a.md"), undefined);
    assert.ok(findId(nodes, "notes/c.md") !== undefined);
  });

  it("gives an unchanged vault the same ids after a restart", async () => {
    const seed = { "a.md": "a", "notes/b.md": "b" };
    const first = await openVault(seed);
    const second = await openVault(seed);

    assert.deepEqual(readPathById(first.ctx.dataAccessService.tree), readPathById(second.ctx.dataAccessService.tree));
  });

  it("reports a content change once, and never the app's own write", async () => {
    const { ctx, writeText } = await openVault({ "a.md": "a" });
    const nodeId = findId(ctx.dataAccessService.tree, "a.md") as string;

    await ctx.fsService.updateDocument({ kind: "markdown", nodeId, text: "mine" });
    const own = await ctx.dataAccessService.applyDiskChanges(new Set(["a.md"]));
    assert.deepEqual(own, { nodes: null, changedFiles: [] });

    await writeText("a.md", "theirs");
    const outside = await ctx.dataAccessService.applyDiskChanges(new Set(["a.md"]));
    assert.equal(outside.nodes, null);
    assert.deepEqual(outside.changedFiles.map((file) => file.nodeId), [nodeId]);

    const again = await ctx.dataAccessService.applyDiskChanges(new Set(["a.md"]));
    assert.deepEqual(again.changedFiles, []);
  });

  it("refuses a save based on a version the disk no longer has", async () => {
    const { ctx, disk, writeText } = await openVault({ "a.md": "a" });
    const nodeId = findId(ctx.dataAccessService.tree, "a.md") as string;

    const opened = await ctx.fsService.fetchDocument(nodeId);
    await writeText("a.md", "theirs");

    await assert.rejects(
      ctx.fsService.updateDocument({ kind: "markdown", nodeId, version: opened.version, text: "mine" }),
      (error: unknown) => error instanceof TRPCError && error.code === "CONFLICT"
    );
    assert.equal(disk.readText("a.md"), "theirs");

    // Without a version the save overwrites (CONF-2).
    await ctx.fsService.updateDocument({ kind: "markdown", nodeId, text: "mine" });
    assert.equal(disk.readText("a.md"), "mine");
  });

  it("writes a deleted document back under its old id, folders included", async () => {
    const { ctx, disk, remove } = await openVault({ "notes/deep/a.md": "a" });
    const nodeId = findId(ctx.dataAccessService.tree, "notes/deep/a.md") as string;

    await remove("notes");
    await ctx.dataAccessService.applyDiskChanges(new Set(["notes"]));
    assert.equal(findId(ctx.dataAccessService.tree, "notes/deep/a.md"), undefined);

    const result = await ctx.fsService.restoreDocument({
      path: "notes/deep/a.md",
      document: { kind: "markdown", nodeId, text: "kept" },
    });

    assert.equal(findId(result.nodes, "notes/deep/a.md"), nodeId);
    assert.equal(disk.readText("notes/deep/a.md"), "kept");
    assert.deepEqual(await ctx.dataAccessService.applyDiskChanges(new Set(["notes"])), { nodes: null, changedFiles: [] });
  });

  it("refuses a stale save of a text file and writes a deleted one back", async () => {
    const { ctx, disk, writeText, remove } = await openVault({ "todo.txt": "a" });
    const nodeId = findId(ctx.dataAccessService.tree, "todo.txt") as string;

    const opened = await ctx.fsService.fetchDocument(nodeId);
    await writeText("todo.txt", "theirs, longer");

    await assert.rejects(
      ctx.fsService.updateDocument({ kind: "text", nodeId, version: opened.version, text: "mine" }),
      (error: unknown) => error instanceof TRPCError && error.code === "CONFLICT"
    );

    await remove("todo.txt");
    await ctx.dataAccessService.applyDiskChanges(new Set(["todo.txt"]));

    const result = await ctx.fsService.restoreDocument({ path: "todo.txt", document: { kind: "text", nodeId, text: "kept" } });

    assert.equal(findId(result.nodes, "todo.txt"), nodeId);
    assert.equal(disk.readText("todo.txt"), "kept");
  });
});

describe("sync service (real watcher)", () => {
  let container: TTestContainer;
  let ctx: TContext;
  let vaultPath: string;
  let published: TVaultChange[];

  // Resolves with the first change that `match` accepts among those published so far or
  // later, or fails after a timeout.
  const waitForChange = async (match: (change: TVaultChange) => boolean): Promise<TVaultChange> => {
    const startedAt = Date.now();

    while (Date.now() - startedAt < EVENT_TIMEOUT_MS) {
      const found = published.find(match);
      if (found !== undefined) {
        return found;
      }

      await wait(20);
    }

    assert.fail(`No matching change within ${EVENT_TIMEOUT_MS} ms. Published: ${JSON.stringify(published)}`);
  };

  beforeEach(async () => {
    container = await createTestContainer(
      { "notes/a.md": "a", ".harwex-notes": null },
      { syncQuietMs: QUIET_MS }
    );
    ctx = container.services;
    vaultPath = container.vaultPath;

    published = [];
    ctx.syncService.subscribe((change) => {
      published.push(change);
    });

    ctx.syncService.start();
    // FSEvents may still deliver the setup writes above. Let them pass before the test.
    await wait(SILENCE_MS);
    await ctx.syncService.settle();
    published = [];
  });

  afterEach(() => {
    container.dispose();
  });

  it("publishes a file created outside the app, and keeps every other id", async () => {
    const before = [...ctx.dataAccessService.tree];

    await fs.writeFile(path.join(vaultPath, "notes", "new.md"), "new");

    const change = await waitForChange((candidate) => candidate.nodes !== null);
    const nodes = change.nodes as readonly TFsNode[];

    assert.ok(findId(nodes, "notes/new.md") !== undefined);
    assert.equal(findId(nodes, "notes/a.md"), findId(before, "notes/a.md"));
    assert.equal(findId(nodes, "notes"), findId(before, "notes"));
  });

  it("publishes a content edit as a changed file with no tree", async () => {
    const nodeId = findId(ctx.dataAccessService.tree, "notes/a.md") as string;

    await fs.writeFile(path.join(vaultPath, "notes", "a.md"), "edited outside");

    const change = await waitForChange((candidate) => candidate.changedFiles.some((file) => file.nodeId === nodeId));
    assert.equal(change.nodes, null);
  });

  it("publishes a delete and a rename as the tree without the old path", async () => {
    const nodeId = findId(ctx.dataAccessService.tree, "notes/a.md") as string;

    await fs.rename(path.join(vaultPath, "notes", "a.md"), path.join(vaultPath, "notes", "b.md"));

    const change = await waitForChange((candidate) => {
      return candidate.nodes !== null && findId(candidate.nodes, "notes/b.md") !== undefined;
    });
    const nodes = change.nodes as readonly TFsNode[];

    assert.equal(findId(nodes, "notes/a.md"), undefined);
    assert.notEqual(findId(nodes, "notes/b.md"), nodeId);
  });

  it("publishes nothing for the app's own saves and creations", async () => {
    const nodeId = findId(ctx.dataAccessService.tree, "notes/a.md") as string;

    await ctx.fsService.updateDocument({ kind: "markdown", nodeId, text: "saved by the app" });
    await ctx.fsService.updateDocument({ kind: "markdown", nodeId, text: "saved again" });
    await ctx.fsService.createNode({ parentId: null, name: "created.md", kind: "markdown" });

    await wait(SILENCE_MS);
    await ctx.syncService.settle();

    assert.deepEqual(published, []);
  });

  it("publishes nothing for changes inside the state folder or excluded folders", async () => {
    await fs.writeFile(path.join(vaultPath, ".harwex-notes", "state.sqlite"), "state");
    await fs.mkdir(path.join(vaultPath, "node_modules"));
    await fs.writeFile(path.join(vaultPath, "node_modules", "x.js"), "x");

    await wait(SILENCE_MS);
    await ctx.syncService.settle();

    // Creating the excluded folder itself is an event in the vault root. It rescans and
    // finds nothing new to list.
    assert.deepEqual(published, []);
  });
});
