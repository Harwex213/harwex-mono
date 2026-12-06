import { initTRPC } from "@trpc/server";
import type { TServices } from "../di/container.js";

// A procedure gets every service of the container and calls the one it needs.
type TContext = TServices;

// The change stream is a server-sent event stream. A ping every few seconds keeps proxies
// from closing an idle stream, and lets the client notice a backend that went away
// without closing it: no ping for a while counts as a lost connection (SYNC-7).
const SSE_PING_INTERVAL_MS = 5000;
const SSE_CLIENT_RECONNECT_AFTER_MS = 12000;

const t = initTRPC.context<TContext>().create({
  sse: {
    ping: { enabled: true, intervalMs: SSE_PING_INTERVAL_MS },
    client: { reconnectAfterInactivityMs: SSE_CLIENT_RECONNECT_AFTER_MS },
  },
});

const router = t.router;
const publicProcedure = t.procedure;

export { router, publicProcedure };
export type { TContext };
