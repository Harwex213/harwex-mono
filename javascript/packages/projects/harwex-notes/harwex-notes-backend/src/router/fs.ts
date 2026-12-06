import {
  createNodeInputSchema,
  documentSchema,
  moveNodeInputSchema,
  nodeByIdInputSchema,
  renameNodeInputSchema,
  restoreDocumentInputSchema,
  searchContentInputSchema,
} from "@hw/harwex-notes-protocol";
import { publicProcedure, router } from "../core/trpc.js";

const fsRouter = router({
  tree: publicProcedure.query(({ ctx }) => {
    return ctx.fsService.fetchTree();
  }),
  document: publicProcedure.input(nodeByIdInputSchema).query(({ ctx, input }) => {
    return ctx.fsService.fetchDocument(input.nodeId);
  }),
  // Answers the version the file has after the save.
  updateDocument: publicProcedure.input(documentSchema).mutation(({ ctx, input }) => {
    return ctx.fsService.updateDocument(input);
  }),
  restoreDocument: publicProcedure.input(restoreDocumentInputSchema).mutation(({ ctx, input }) => {
    return ctx.fsService.restoreDocument(input);
  }),
  createNode: publicProcedure.input(createNodeInputSchema).mutation(({ ctx, input }) => {
    return ctx.fsService.createNode(input);
  }),
  renameNode: publicProcedure.input(renameNodeInputSchema).mutation(({ ctx, input }) => {
    return ctx.fsService.renameNode(input.nodeId, input.name);
  }),
  moveNode: publicProcedure.input(moveNodeInputSchema).mutation(({ ctx, input }) => {
    return ctx.fsService.moveNode(input.nodeId, input.parentId);
  }),
  deleteNode: publicProcedure.input(nodeByIdInputSchema).mutation(({ ctx, input }) => {
    return ctx.fsService.deleteNode(input.nodeId);
  }),
  // Content search over a slice of the vault (SRCH-5 to SRCH-7). Names are matched on
  // the client, which already holds the tree.
  search: publicProcedure.input(searchContentInputSchema).query(({ ctx, input }) => {
    return ctx.searchService.searchContent(input);
  }),
  // Changes made to the vault outside the app, as they happen (SYNC-1). A client that
  // (re)connects reads the tree and its open files itself (SYNC-8); the stream carries
  // only what changes after that.
  changes: publicProcedure.subscription(async function* ({ ctx, signal }) {
    // Before the watcher starts the stream stays open and quiet. Ending it would look to
    // the client like a lost connection.
    yield* ctx.syncService.stream(signal);
  }),
});

export { fsRouter };
