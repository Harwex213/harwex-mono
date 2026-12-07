import { batch } from "@preact/signals-react";
import { ensureDocument, flushDocument } from "./documents-state";
import { isVaultHref, resolveVaultLink } from "./vault-links";
import type { TStore } from "../store/store";
import type { TApiClient } from "../api/api";

// The v2 page shows one path at a time. A file on show is the only open tab, so saving,
// conflicts and outside changes work on it the way they work on the active tab of v1.
const showPath = (store: TStore, api: TApiClient, path: string) => {
  const node = path === "" ? null : (store.derived.nodeByPath.peek().get(path) ?? null);
  const fileId = node !== null && node.kind !== "folder" ? node.id : null;
  const previousId = store.tabs.activeId.peek();

  // The file the user leaves keeps its document, so its pending changes still reach the
  // disk and a step back shows it as it was.
  if (previousId !== null && previousId !== fileId) {
    void flushDocument(store, api, previousId);
  }

  batch(() => {
    store.location.path.value = path;
    store.location.nodeId.value = node?.id ?? null;
    store.tabs.linkError.value = null;
    store.tabs.openIds.value = fileId === null ? [] : [fileId];
    store.tabs.activeId.value = fileId;
  });

  if (fileId !== null) {
    ensureDocument(store, api, fileId);
  }
};

const navigateAction = (store: TStore, api: TApiClient, path: string) => {
  const target = store.derived.locationTarget.peek();

  // A click on the page already on show adds no history entry.
  if ((target.status === "folder" || target.status === "file" || target.status === "missing") && target.path === path) {
    return;
  }

  // One batch, so the address hook sees the new page and the push together. Apart, it
  // would replace the current entry first and find nothing left to push.
  batch(() => {
    showPath(store, api, path);
    store.location.pushCount.value = store.location.pushCount.peek() + 1;
  });
};

const locationChangedAction = (store: TStore, api: TApiClient, path: string) => {
  showPath(store, api, path);
};

// A vault link opens its file or its folder as the next page. A link that names nothing
// says why next to the document (MD-6, MD-7, EX-9).
const followVaultLinkAction = (store: TStore, api: TApiClient, fromNodeId: string, href: string) => {
  if (!isVaultHref(href)) {
    return;
  }

  const target = resolveVaultLink(store.fs.nodes.peek(), fromNodeId, href);
  if (target.status === "refused") {
    store.tabs.linkError.value = target.message;

    return;
  }

  const path = store.derived.pathById.peek().get(target.node.id);
  if (path === undefined) {
    return;
  }

  navigateAction(store, api, path);
};

export { followVaultLinkAction, locationChangedAction, navigateAction };
