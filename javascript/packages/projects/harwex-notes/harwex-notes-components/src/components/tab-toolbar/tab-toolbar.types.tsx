// How a status reads. Each tone has its own glyph, so it never reads by colour alone.
type TTabToolbarStatusTone = "neutral" | "busy" | "success" | "warning" | "danger";

type TTabToolbarStatus = {
  tone: TTabToolbarStatusTone;
  // The short word shown in the bar, such as "Saved" or "Saving…".
  label: string;
  // A longer explanation shown as the tooltip.
  detail?: string | null;
};

// The toolbar has nothing of the domain to change, so it has no registry. Opening the
// settings is a decision of the host's UI.
type TTabToolbarProps = {
  title: string;
  // Null hides the status.
  status?: TTabToolbarStatus | null;
  // Null hides the settings button.
  onSettingsClick?: (() => void) | null;
  // The settings button's accessible name and tooltip.
  settingsLabel?: string;
};

export type { TTabToolbarProps, TTabToolbarStatus, TTabToolbarStatusTone };
