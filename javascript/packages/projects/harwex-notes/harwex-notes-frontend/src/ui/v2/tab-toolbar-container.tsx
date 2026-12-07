import { useSignals } from "@preact/signals-react/runtime";
import { TabToolbar } from "@hw/harwex-notes-components";
import { useStore } from "../../store/store";
import type { FC } from "react";
import type { TTabSaveState, TTabToolbarStatus } from "@hw/harwex-notes-components";
import type { TDocumentEntry } from "../../store/store";

const STATUS_BY_SAVE_STATE: Readonly<Record<TTabSaveState, TTabToolbarStatus>> = {
  loading: { tone: "busy", label: "Opening…" },
  saved: { tone: "success", label: "Saved" },
  unsaved: { tone: "neutral", label: "Unsaved changes" },
  saving: { tone: "busy", label: "Saving…" },
  failed: { tone: "danger", label: "Save failed" },
  conflict: { tone: "warning", label: "Conflict", detail: "The file changed on disk while you edited it." },
  deleted: { tone: "danger", label: "Deleted on disk" },
};

// No save can land while the vault is out of reach, so this outranks every save state
// (SYNC-7).
const OFFLINE_STATUS: TTabToolbarStatus = {
  tone: "warning",
  label: "Offline",
  detail: "The vault cannot be reached. Changes are kept and saved when it is back.",
};

const readSaveState = (entry: TDocumentEntry | null): TTabSaveState => {
  if (entry === null || entry.status === "loading") {
    return "loading";
  }

  if (entry.status === "error") {
    return "failed";
  }

  return entry.save.state;
};

const readStatus = (entry: TDocumentEntry | null, isOffline: boolean): TTabToolbarStatus | null => {
  if (isOffline) {
    return OFFLINE_STATUS;
  }

  // An image or a page is never edited, so it has no save state to show.
  if (entry?.status === "ready" && (entry.document.kind === "image" || entry.document.kind === "html")) {
    return null;
  }

  const status = STATUS_BY_SAVE_STATE[readSaveState(entry)];

  if (entry?.status === "error") {
    return { ...status, label: "Cannot open", detail: entry.message };
  }

  if (entry?.status === "ready" && entry.save.state === "failed") {
    return { ...status, detail: entry.save.message };
  }

  return status;
};

type TTabToolbarContainerProps = {
  title: string;
  onSettingsClick: () => void;
};

const TabToolbarContainer: FC<TTabToolbarContainerProps> = ({ title, onSettingsClick }) => {
  useSignals();

  const store = useStore();
  const entry = store.derived.activeEntry.value;
  const isOffline = store.sync.status.value === "offline";

  return (
    <TabToolbar
      onSettingsClick={onSettingsClick}
      settingsLabel={"Settings (⌘,)"}
      status={readStatus(entry, isOffline)}
      title={title}
    />
  );
};

export { TabToolbarContainer };
