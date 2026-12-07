import { useSignals } from "@preact/signals-react/runtime";
import { FolderViewer } from "@hw/harwex-notes-components";
import { useStore } from "../../store/store";
import type { FC } from "react";
import type { TNavigateAction } from "@hw/harwex-notes-protocol";

type TFolderViewerContainerRegistrySlice = {
  navigateAction: TNavigateAction;
};

type TFolderViewerContainerProps = {
  // The folder on show. Null is the vault root.
  folderId: string | null;
  registry: TFolderViewerContainerRegistrySlice;
};

const FolderViewerContainer: FC<TFolderViewerContainerProps> = ({ folderId, registry }) => {
  useSignals();

  const store = useStore();
  const pathById = store.derived.pathById.value;

  // The viewer speaks in node ids, the location in vault paths.
  const navigateToNode = (nodeId: string | null) => {
    if (nodeId === null) {
      registry.navigateAction("");

      return;
    }

    const path = pathById.get(nodeId);
    if (path !== undefined) {
      registry.navigateAction(path);
    }
  };

  return (
    <FolderViewer
      error={store.fs.error.value}
      folderId={folderId}
      nodes={store.fs.nodes.value}
      onNavigate={navigateToNode}
      registry={{ openNodeAction: navigateToNode }}
    />
  );
};

export { FolderViewerContainer };
