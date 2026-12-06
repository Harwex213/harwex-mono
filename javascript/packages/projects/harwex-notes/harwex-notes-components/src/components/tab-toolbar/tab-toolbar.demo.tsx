import { signal } from "@preact/signals-react";
import { useSignals } from "@preact/signals-react/runtime";
import { TabToolbar } from "./tab-toolbar";
import type { CSSProperties } from "react";
import type { TTabToolbarStatus, TTabToolbarStatusTone } from "./tab-toolbar.types";
import type { TDemo } from "../../../dev/demo";

// One status per tone, with the wording the app would use for a document tab.
const STATUS_BY_TONE: Readonly<Record<TTabToolbarStatusTone, TTabToolbarStatus>> = {
  neutral: { tone: "neutral", label: "Unsaved changes" },
  busy: { tone: "busy", label: "Saving…" },
  success: { tone: "success", label: "Saved", detail: "Saved to disk at 11:30:37" },
  warning: { tone: "warning", label: "Conflict", detail: "The file changed on disk while you edited it." },
  danger: { tone: "danger", label: "Save failed", detail: "The server did not answer. The next edit retries." },
};

const TONES: readonly TTabToolbarStatusTone[] = ["neutral", "busy", "success", "warning", "danger"];

const LONG_TITLE = "a-rather-long-file-name-that-keeps-going-until-the-toolbar-has-to-cut-it.md";

// The host's dark palette, scoped to the demo frame so the playground itself stays light.
const DARK_TOKENS: CSSProperties = {
  "--color-canvas": "#17181a",
  "--color-surface": "#1e2023",
  "--color-surface-sunken": "#24272b",
  "--color-border": "#32353a",
  "--color-border-strong": "#4a4e55",
  "--color-text": "#e6e5e1",
  "--color-text-muted": "#9fa0a2",
  "--color-text-faint": "#74767a",
  "--color-accent": "#7fb0e8",
  "--color-accent-subtle": "#24303d",
  "--color-danger": "#e08b80",
  "--color-success": "#6cc497",
  "--color-warning": "#e0b45f",
} as CSSProperties;

// A stand-in for the host: the status of the main tab and whether it offers settings.
const tone = signal<TTabToolbarStatusTone | "none">("success");
const hasSettings = signal(true);
const theme = signal<"light" | "dark">("light");
const log = signal<readonly string[]>([]);

const report = (line: string) => {
  log.value = [line, ...log.peek()].slice(0, 8);
};

const reset = () => {
  tone.value = "success";
  hasSettings.value = true;
  log.value = [];
};

const Demo = () => {
  useSignals();

  const frameStyle: CSSProperties = {
    ...(theme.value === "dark" ? DARK_TOKENS : {}),
    display: "flex",
    flexDirection: "column",
    gap: 16,
    padding: 16,
    background: "var(--color-canvas, #f6f6f4)",
    color: "var(--color-text, #1d1c1a)",
    border: "1px solid var(--color-border, #d9d7d1)",
    borderRadius: 8,
  };

  const paneStyle: CSSProperties = {
    display: "flex",
    flexDirection: "column",
    border: "1px solid var(--color-border, #d9d7d1)",
    borderRadius: 6,
    overflow: "hidden",
    background: "var(--color-surface, #ffffff)",
  };

  const bodyStyle: CSSProperties = { padding: 16, minHeight: 60, opacity: 0.6 };
  const controlStyle: CSSProperties = { display: "flex", gap: 6, alignItems: "center" };

  const status = tone.value === "none" ? null : STATUS_BY_TONE[tone.value];
  const onSettingsClick = hasSettings.value
    ? () => {
        report("onSettingsClick plan.md");
      }
    : null;

  return (
    <div style={{ display: "flex", flexDirection: "column", gap: 12 }}>
      <div style={{ display: "flex", gap: 12, alignItems: "center", flexWrap: "wrap" }}>
        <label style={controlStyle}>
          {"Theme"}
          <select
            onChange={(event) => {
              theme.value = event.target.value as typeof theme.value;
            }}
            value={theme.value}
          >
            <option value="light">{"light"}</option>
            <option value="dark">{"dark"}</option>
          </select>
        </label>

        <label style={controlStyle}>
          {"Status"}
          <select
            onChange={(event) => {
              tone.value = event.target.value as typeof tone.value;
            }}
            value={tone.value}
          >
            <option value="none">{"none"}</option>
            {TONES.map((candidate) => (
              <option key={candidate} value={candidate}>
                {candidate}
              </option>
            ))}
          </select>
        </label>

        <label style={controlStyle}>
          <input
            checked={hasSettings.value}
            onChange={(event) => {
              hasSettings.value = event.target.checked;
            }}
            type="checkbox"
          />
          {"Settings button"}
        </label>

        <button onClick={reset} type="button">
          {"Reset"}
        </button>
      </div>

      <div style={frameStyle}>
        <div style={paneStyle}>
          <TabToolbar onSettingsClick={onSettingsClick} status={status} title="plan.md" />
          <div style={bodyStyle}>{"Viewer for plan.md"}</div>
        </div>

        <div style={paneStyle}>
          <TabToolbar title="Title only: no status, no settings" />
        </div>

        {TONES.map((candidate) => (
          <div key={candidate} style={paneStyle}>
            <TabToolbar
              onSettingsClick={() => report(`onSettingsClick ${candidate}`)}
              settingsLabel={`Settings of ${candidate}.md`}
              status={STATUS_BY_TONE[candidate]}
              title={`${candidate}.md`}
            />
          </div>
        ))}

        <div style={{ ...paneStyle, width: 300 }}>
          <TabToolbar
            onSettingsClick={() => report("onSettingsClick long title")}
            status={STATUS_BY_TONE.busy}
            title={LONG_TITLE}
          />
          <div style={bodyStyle}>{"A narrow pane cuts the title, not the status."}</div>
        </div>
      </div>

      <pre style={{ margin: 0, fontSize: 12, opacity: 0.8 }}>{log.value.join("\n") || "—"}</pre>
    </div>
  );
};

const demo: TDemo = {
  title: "Tab toolbar",
  component: Demo,
};

export default demo;
