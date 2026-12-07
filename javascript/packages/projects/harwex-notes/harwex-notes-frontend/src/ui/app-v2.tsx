import "./app-v2.css";
import { useSignals } from "@preact/signals-react/runtime";
import { SettingsModal } from "@hw/harwex-notes-components";
import { EXCALIDRAW_DEFAULT_STYLE_SETTING } from "@hw/harwex-notes-protocol";
import { useEffect, useState } from "react";
import { ConflictModalContainer } from "./components/conflict-modal-container";
import { DeletedFileLine } from "./components/deleted-file-line";
import { LinkErrorLine } from "./components/link-error-line";
import { ViewerPane } from "./components/viewer-pane";
import { FolderViewerContainer } from "./v2/folder-viewer-container";
import { TabToolbarContainer } from "./v2/tab-toolbar-container";
import { useUrlSync } from "./v2/use-url-sync";
import { useStore } from "../store/store";
import type { FC } from "react";
import type { TAppRegistry, TFsNode } from "@hw/harwex-notes-protocol";

type TAppV2Props = {
  registry: TAppRegistry;
};

// The deepest folder on the path that still exists, so a dead address offers a way back.
const readNearestFolderPath = (nodeByPath: ReadonlyMap<string, TFsNode>, path: string): string => {
  const segments = path.split("/");

  while (segments.length > 0) {
    segments.pop();

    const candidate = segments.join("/");
    if (candidate === "" || nodeByPath.get(candidate)?.kind === "folder") {
      return candidate;
    }
  }

  return "";
};

const isChord = (event: KeyboardEvent) => {
  return (event.metaKey || event.ctrlKey) && !event.altKey && !event.shiftKey;
};

// The v2 shell: the page is a browser of the vault. The address names one folder or one
// file, and each step is a history entry.
const AppV2: FC<TAppV2Props> = ({ registry }) => {
  useSignals();
  useUrlSync(registry);

  const store = useStore();
  const target = store.derived.locationTarget.value;
  const [isSettingsOpen, setIsSettingsOpen] = useState(false);

  // Cmd+S (Ctrl+S elsewhere) flushes pending saves instead of the browser's "save page".
  // Cmd+, opens the settings, the usual chord on the Mac (SET-1).
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!isChord(event)) {
        return;
      }

      if (event.key.toLowerCase() === "s") {
        event.preventDefault();
        registry.flushDocumentsAction();
      } else if (event.key === ",") {
        event.preventDefault();
        setIsSettingsOpen((open) => !open);
      }
    };

    window.addEventListener("keydown", onKeyDown);

    return () => {
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [registry]);

  // Inside v2 a vault link navigates, so its folder opens as a page too.
  const viewerRegistry = { ...registry, openVaultLinkAction: registry.followVaultLinkAction };

  const renderPage = () => {
    if (target.status === "loading") {
      return <p className="app-v2__message">{"Reading the vault…"}</p>;
    }

    if (target.status === "error") {
      return <p className="app-v2__message app-v2__message--error">{target.message}</p>;
    }

    if (target.status === "missing") {
      const backPath = readNearestFolderPath(store.derived.nodeByPath.value, target.path);

      return (
        <div className="app-v2__message">
          <p className="app-v2__message-text">{`There is nothing at /${target.path} in the vault.`}</p>

          <button className="app-v2__back" onClick={() => registry.navigateAction(backPath)} type="button">
            {`Open /${backPath === "" ? "" : `${backPath}/`}`}
          </button>
        </div>
      );
    }

    if (target.status === "folder") {
      return <FolderViewerContainer folderId={target.node?.id ?? null} registry={registry} />;
    }

    return (
      <div className="app-v2__file">
        <TabToolbarContainer onSettingsClick={() => setIsSettingsOpen(true)} title={target.node.name} />

        <div className="app-v2__lines">
          <LinkErrorLine registry={registry} />
          <DeletedFileLine registry={registry} />
        </div>

        <ViewerPane registry={viewerRegistry} />
      </div>
    );
  };

  return (
    <div className="app-v2">
      {renderPage()}

      <ConflictModalContainer registry={registry} />

      <SettingsModal
        drawingStyle={store.derived.excalidrawDefaultStyle.value}
        isDrawingStyleCustom={store.session.settings.value[EXCALIDRAW_DEFAULT_STYLE_SETTING] !== undefined}
        isOpen={isSettingsOpen}
        onClose={() => setIsSettingsOpen(false)}
        registry={registry}
      />
    </div>
  );
};

export { AppV2 };
