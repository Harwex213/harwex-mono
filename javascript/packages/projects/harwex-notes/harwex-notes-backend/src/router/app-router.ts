import { router } from "../core/trpc.js";
import { fsRouter } from "./fs.js";
import { stateRouter } from "./state.js";

const appRouter = router({
  fs: fsRouter,
  state: stateRouter,
});

// The frontend takes the api types from here, through the "./router" export of the
// package. The file has no side effects, unlike src/index.ts.
type AppRouter = typeof appRouter;

export { appRouter };
export type { AppRouter };
