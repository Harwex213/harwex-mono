import assert from "node:assert/strict";
import { afterEach, beforeEach, describe, it } from "node:test";
import { TRPCError } from "@trpc/server";
import { SAMPLE_VAULT } from "../../sample-vault/sample-vault.js";
import { createTestContainer } from "../../di/test-container.js";
import { findNodeByRawPath, RAW_URL_PREFIX } from "./raw-service.js";
import type { TContext } from "../../core/trpc.js";
import type { TTestContainer } from "../../di/test-container.js";

let container: TTestContainer;
let ctx: TContext;

const nodeIdByRawPath = (rawPath: string): string => {
  const node = findNodeByRawPath(ctx.dataAccessService.tree, rawPath);
  assert.ok(node, `"${rawPath}" is missing from the tree`);

  return node.id;
};

beforeEach(async () => {
  container = await createTestContainer(SAMPLE_VAULT);
  ctx = container.services;
});

afterEach(() => {
  container.dispose();
});

describe("raw files", () => {
  it("serves a file by its path inside the vault", async () => {
    const file = await ctx.rawService.readRawFile("Media/site/style.css");

    assert.ok(file);
    assert.equal(file.name, "style.css");
    assert.match(new TextDecoder().decode(file.bytes), /background/);
  });

  it("serves binary content unchanged", async () => {
    const file = await ctx.rawService.readRawFile("Media/blocks.png");

    assert.ok(file);
    assert.deepEqual([...file.bytes.subarray(1, 4)], [0x50, 0x4e, 0x47]);
  });

  it("decodes percent-encoded segments", async () => {
    await ctx.fsService.createNode({ parentId: null, name: "my page.html", kind: "file" });

    assert.ok(await ctx.rawService.readRawFile("my%20page.html"));
  });

  it("finds nothing outside the vault, in excluded folders or for a folder", async () => {
    assert.equal(await ctx.rawService.readRawFile("../etc/passwd"), null);
    assert.equal(await ctx.rawService.readRawFile("Media/../index.html"), null);
    assert.equal(await ctx.rawService.readRawFile("Media/%2e%2e/index.html"), null);
    assert.equal(await ctx.rawService.readRawFile("Media%2Fsite%2Fstyle.css"), null);
    assert.equal(await ctx.rawService.readRawFile("Media//blocks.png"), null);
    assert.equal(await ctx.rawService.readRawFile("node_modules/some-package/index.js"), null);
    assert.equal(await ctx.rawService.readRawFile("Media"), null);
    assert.equal(await ctx.rawService.readRawFile("%E0%A4%A"), null);
  });
});

describe("image and html documents", () => {
  it("opens an image as a raw URL", async () => {
    const document = await ctx.fsService.fetchDocument(nodeIdByRawPath("Media/blocks.png"));

    assert.equal(document.kind, "image");
    if (document.kind === "image") {
      assert.ok(document.src.startsWith(`${RAW_URL_PREFIX}/Media/blocks.png?v=`));
    }
  });

  it("opens an html page as a raw URL with encoded segments", async () => {
    const { node } = await ctx.fsService.createNode({ parentId: null, name: "my page.html", kind: "file" });
    const document = await ctx.fsService.fetchDocument(node.id);

    assert.equal(document.kind, "html");
    if (document.kind === "html") {
      assert.ok(document.src.startsWith(`${RAW_URL_PREFIX}/my%20page.html?v=`));
    }
  });

  it("never writes an html page", async () => {
    const nodeId = nodeIdByRawPath("Media/site/index.html");

    await assert.rejects(ctx.fsService.updateDocument({ kind: "html", nodeId, src: "x" }), TRPCError);
  });

  it("refuses to create an image", async () => {
    await assert.rejects(
      ctx.fsService.createNode({ parentId: null, name: "new.png", kind: "file" }),
      /cannot create an image/
    );
  });
});
