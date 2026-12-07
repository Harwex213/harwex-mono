import { signal } from "@preact/signals-react";

// What the v2 page shows. The address bar mirrors it, see `ui/v2/use-url-sync.ts`.
const createLocationState = () => ({
  // The vault path on show: "" is the root, "notes/plan.md" a file, "notes" a folder.
  // Null until the address has been read once.
  path: signal<string | null>(null),
  // The node the path named when it was opened. A rename or a move keeps the id, so the
  // page follows the node and the address follows the page.
  nodeId: signal<string | null>(null),
  // Grows by one with every navigation by the user. Each step adds one history entry.
  pushCount: signal(0),
});

type TLocationSlice = ReturnType<typeof createLocationState>;

export type { TLocationSlice };
export { createLocationState };
