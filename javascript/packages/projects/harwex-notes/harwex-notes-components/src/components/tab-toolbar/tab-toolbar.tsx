import "./tab-toolbar.css";
import type { FC } from "react";
import type { TTabToolbarProps, TTabToolbarStatusTone } from "./tab-toolbar.types";

type TStatusGlyphProps = {
  tone: TTabToolbarStatusTone;
};

// One shape per tone: a dot for neutral, a broken ring for work in progress, a tick for
// success, a triangle for a warning and a crossed circle for a failure.
const StatusGlyph: FC<TStatusGlyphProps> = ({ tone }) => {
  return (
    <svg aria-hidden="true" className="tab-toolbar__glyph" fill="none" focusable="false" viewBox="0 0 12 12">
      {tone === "neutral" ? <circle cx="6" cy="6" fill="currentColor" r="2.6" /> : null}

      {tone === "busy" ? (
        <circle
          cx="6"
          cy="6"
          r="3.8"
          stroke="currentColor"
          strokeDasharray="15 9"
          strokeLinecap="round"
          strokeWidth="1.6"
        />
      ) : null}

      {tone === "success" ? (
        <path
          d="M2.4 6.4 4.9 8.8 9.6 3.4"
          stroke="currentColor"
          strokeLinecap="round"
          strokeLinejoin="round"
          strokeWidth="1.6"
        />
      ) : null}

      {tone === "warning" ? (
        <>
          <path d="M6 1.6 11 10.6H1z" stroke="currentColor" strokeLinejoin="round" strokeWidth="1.4" />
          <path d="M6 4.6v3M6 9.2v.2" stroke="currentColor" strokeLinecap="round" strokeWidth="1.4" />
        </>
      ) : null}

      {tone === "danger" ? (
        <>
          <circle cx="6" cy="6" r="4.4" stroke="currentColor" strokeWidth="1.4" />
          <path d="M4.2 4.2l3.6 3.6M7.8 4.2 4.2 7.8" stroke="currentColor" strokeLinecap="round" strokeWidth="1.4" />
        </>
      ) : null}
    </svg>
  );
};

const GearIcon: FC = () => {
  return (
    <svg aria-hidden="true" className="tab-toolbar__gear" fill="none" focusable="false" viewBox="0 0 16 16">
      <path
        d="M6.9 1.6h2.2l.4 1.8 1.2.7 1.8-.6 1.1 1.9-1.4 1.2v1.4l1.4 1.2-1.1 1.9-1.8-.6-1.2.7-.4 1.8H6.9l-.4-1.8-1.2-.7-1.8.6-1.1-1.9 1.4-1.2V7.3L2.4 6.1l1.1-1.9 1.8.6 1.2-.7z"
        stroke="currentColor"
        strokeLinejoin="round"
        strokeWidth="1.2"
      />
      <circle cx="8" cy="8" r="2" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
};

const TabToolbar: FC<TTabToolbarProps> = ({
  title,
  status = null,
  onSettingsClick = null,
  settingsLabel = "Settings",
}) => {
  return (
    <div className="tab-toolbar" role="toolbar" aria-label={title}>
      <span className="tab-toolbar__title" title={title}>
        {title}
      </span>

      {status === null ? null : (
        // A live region, so a screen reader hears "Saving…" turn into "Saved".
        <span
          aria-live="polite"
          className={`tab-toolbar__status tab-toolbar__status--${status.tone}`}
          role="status"
          title={status.detail ?? status.label}
        >
          <StatusGlyph tone={status.tone} />
          <span className="tab-toolbar__status-label">{status.label}</span>
        </span>
      )}

      <span className="tab-toolbar__spacer" />

      {onSettingsClick === null ? null : (
        <button
          aria-label={settingsLabel}
          className="tab-toolbar__button"
          onClick={onSettingsClick}
          title={settingsLabel}
          type="button"
        >
          <GearIcon />
        </button>
      )}
    </div>
  );
};

export { TabToolbar };
