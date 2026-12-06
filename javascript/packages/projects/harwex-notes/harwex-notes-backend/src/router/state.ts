import {
  nodeStateInputSchema,
  setNodeStateInputSchema,
  setSettingInputSchema,
  settingInputSchema,
  treeStateSchema,
} from "@hw/harwex-notes-protocol";
import { publicProcedure, router } from "../core/trpc.js";

// tRPC serialises a `void` output to `never` on the client, so every mutation answers with
// an explicit `null`. A read of a missing row answers `null` too.
const stateRouter = router({
  tree: publicProcedure.query(({ ctx }) => {
    return ctx.stateService.readTreeState();
  }),
  setTree: publicProcedure.input(treeStateSchema).mutation(({ ctx, input }) => {
    ctx.stateService.writeTreeState(input);

    return null;
  }),
  getNodeState: publicProcedure.input(nodeStateInputSchema).query(({ ctx, input }) => {
    return ctx.stateService.readNodeState(input.path, input.key);
  }),
  setNodeState: publicProcedure.input(setNodeStateInputSchema).mutation(({ ctx, input }) => {
    ctx.stateService.writeNodeState(input.path, input.key, input.value);

    return null;
  }),
  settings: publicProcedure.query(({ ctx }) => {
    return ctx.stateService.readSettings();
  }),
  getSetting: publicProcedure.input(settingInputSchema).query(({ ctx, input }) => {
    return ctx.stateService.readSetting(input.key);
  }),
  setSetting: publicProcedure.input(setSettingInputSchema).mutation(({ ctx, input }) => {
    ctx.stateService.writeSetting(input.key, input.value);

    return null;
  }),
});

export { stateRouter };
