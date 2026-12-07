import { effect } from "@preact/signals-react";
import { useEffect, useRef } from "react";
import { useStore } from "../../store/store";
import type { TLocationChangedAction } from "@hw/harwex-notes-protocol";
import type { TLocationTarget } from "../../store/store";

// The address is the vault path itself. The site root reserves only `/api` (the backend)
// and `/_app` (the bundle, see rspack.config.mjs), so a vault folder named `api` cannot be
// opened by address.
const URL_PREFIX = "/";

const APP_TITLE = "Harwex Notes";

type TUrlSyncRegistrySlice = {
  locationChangedAction: TLocationChangedAction;
};

const decodeSegment = (segment: string) => {
  try {
    return decodeURIComponent(segment);
  } catch {
    return segment;
  }
};

// "/notes/plan.md" and "/notes/" give "notes/plan.md" and "notes".
const readUrlPath = (): string => {
  const pathname = window.location.pathname;
  if (!pathname.startsWith(URL_PREFIX)) {
    return "";
  }

  return pathname
    .slice(URL_PREFIX.length)
    .split("/")
    .filter((segment) => segment.length > 0)
    .map(decodeSegment)
    .join("/");
};

// A folder ends with a slash, the way a directory listing does.
const buildUrl = (path: string, isFolder: boolean): string => {
  if (path === "") {
    return URL_PREFIX;
  }

  const encoded = path.split("/").map(encodeURIComponent).join("/");

  return `${URL_PREFIX}${encoded}${isFolder ? "/" : ""}`;
};

const readTargetUrl = (target: TLocationTarget): string | null => {
  if (target.status === "folder") {
    return buildUrl(target.path, true);
  }

  if (target.status === "file") {
    return buildUrl(target.path, false);
  }

  // A missing path keeps the address the user typed.
  return null;
};

const readTargetTitle = (target: TLocationTarget): string => {
  if (target.status === "folder") {
    return target.node === null ? APP_TITLE : `${target.node.name}/ — ${APP_TITLE}`;
  }

  if (target.status === "file") {
    return `${target.node.name} — ${APP_TITLE}`;
  }

  return APP_TITLE;
};

// The address bar and the browser history mirror `store.location`. The domain never
// touches `window.history`: this hook reads the address into the store and writes the
// store back into the address.
const useUrlSync = (registry: TUrlSyncRegistrySlice) => {
  const store = useStore();
  const isStartedRef = useRef(false);
  const isTreeLoading = store.fs.isLoading.value;

  // The first address is read once the tree is there, because a path means nothing
  // without the nodes it names.
  useEffect(() => {
    if (isTreeLoading || isStartedRef.current) {
      return;
    }

    isStartedRef.current = true;
    registry.locationChangedAction(readUrlPath());
  }, [isTreeLoading, registry]);

  useEffect(() => {
    const onPopState = () => {
      registry.locationChangedAction(readUrlPath());
    };

    window.addEventListener("popstate", onPopState);

    return () => {
      window.removeEventListener("popstate", onPopState);
    };
  }, [registry]);

  useEffect(() => {
    let lastPushCount = store.location.pushCount.peek();

    return effect(() => {
      const target = store.derived.locationTarget.value;
      const pushCount = store.location.pushCount.value;
      const isPush = pushCount !== lastPushCount;

      lastPushCount = pushCount;
      document.title = readTargetTitle(target);

      const url = readTargetUrl(target);
      if (url === null || url === window.location.pathname) {
        return;
      }

      // A rename, a move or a corrected address replaces the entry instead of adding one.
      if (isPush) {
        window.history.pushState(null, "", url);
      } else {
        window.history.replaceState(null, "", url);
      }
    });
  }, [store]);
};

export { useUrlSync };
