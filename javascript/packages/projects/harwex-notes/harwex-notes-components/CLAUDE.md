# harwex-notes-components

React component library for `@hw/harwex-notes`. Source-only: `exports.ts` is the package entry and the consumer's rspack compiles the `.tsx`. There is no build step for the library.

## Layout

```
exports.ts                      public API, one grouped export
src/components/<name>/
  <name>.tsx                    the component
  <name>.types.tsx              its props, registry slice and data types
  <name>.css                    its styles
  <name>.demo.tsx               default-exports a `TDemo` for the playground
  <name>-<part>.tsx             optional sub-components (`markdown-source-editor.tsx`)
  <area>-<helper>.ts            optional pure helpers (`fs-rows.ts`, `fs-file-kinds.ts`)
dev/                            the playground; never imported by the library
```

## Adding a component

1. Create `src/components/<name>/` with the four files above.
2. Add the component and every type from `<name>.types.tsx` to `exports.ts`.
3. Do not edit anything under `dev/`. The playground finds `*.demo.tsx` files by name, so parallel branches each adding a component do not conflict.

## Playground

- `yarn dev` starts it on port 8150. Another worktree at the same time: `PORT=8151 yarn dev`.
- The URL hash selects a demo: `http://localhost:8150/#example-button`.
- A demo owns its state (signals at module level or `useState`); the playground passes nothing in.

## Writing a component

### Data in, actions out

- A component is presentational. The host owns the state and passes it in as plain values: `tabs`, `activeId`, `document`. The component does not import signals and does not call `useSignals()`. Only demos use signals.
- A component changes state only through its `registry` prop. The prop type is `T<Name>RegistrySlice`: an object with only the actions this component calls. The action types (`TCloseTabAction`, `TOpenNodeAction`) come from `@hw/harwex-notes-protocol`. A component never declares its own action signature for a domain action.
- A plain callback prop (`onClose`, `onLinkClick`, `resolveImageUrl`) is for a decision that belongs to the host's UI, not to the domain. A new domain action goes into the protocol first.
- A read-only viewer with nothing to change has no `registry` prop (`ImageViewer`, `HtmlViewer`).
- The frontend wraps each component in `<name>-container.tsx`. The container calls `useSignals()`, reads the store and passes the values and the full registry down. Container logic stays in the frontend.

### Types file

- `<name>.types.tsx` holds `T<Name>Props`, `T<Name>RegistrySlice` and the data types the props use (`TTab`, `TFsDraft`). The component file imports them from there.
- Props that are data are required. Props that tune the view are optional with a default: `theme`, `readOnly`, `isBusy`, `message = null`.
- Collections are `readonly T[]` or `ReadonlyMap`. "Nothing" is `null`, not `undefined`.
- A prop whose meaning is not obvious from its name gets a one-line comment above it. The comment names the requirement ID if one exists: `// A refused open (FEED-4, TAB-2).`

### State and effects

- `useState`, `useRef`, `useEffect` hold view state only: an open menu, a drag, the text of a draft name, DOM measurements. Anything another component might need goes to the host through the registry.
- `useMemo` is fine for derived view data inside a component (`fs-viewer` rows). Move the computation into a pure `.ts` helper next to the component when it grows.
- Constants and lookup tables live at module level: `const SAVE_STATE_LABEL: Readonly<Record<TTabSaveState, string>> = ...`.

### Accessibility

- Use real elements and roles: `button type="button"`, `role="tablist"` / `role="tab"`, `aria-selected`, `aria-label`. Decorative SVG gets `aria-hidden="true" focusable="false"`.
- Every pointer action has a keyboard path. A list is one tab stop and arrows move inside it.
- A state never reads by colour alone. Add a shape, a label or a tooltip.

### Styles

- One plain CSS file per component. Class names are BEM-like and prefixed with the component name: `.tabs-bar__tab--active`.
- The root class declares component tokens `--<prefix>-*`. Each colour token maps a host token with a light fallback: `--tabs-text: var(--color-text, #1d1c1a)`. Sizes, gaps and radii are tokens too.
- The rules read only the component tokens, never `--color-*` directly and never raw values. A host restyles a component by overriding tokens on its root class.
- Start the file with the comment that states this contract (see `tabs-bar.css`).

### Demo

- The demo is a stand-in for the host store. State is module-level signals. The demo builds its own `T<Name>RegistrySlice` that changes those signals by the same rules the app uses.
- The demo shows a log of the actions the component called, a Reset button and a light/dark switch. The dark palette is a `DARK_TOKENS` object applied to the demo frame only.
- The demo covers the edge cases next to the normal case: an empty list, a long name, every state of an enum, a narrow width.

## Conventions

- Follow `javascript/CLAUDE.md` and the UI conventions of `harwex-notes-frontend/CLAUDE.md`: `T`-prefixed types, `import type` after value imports, JSX text as `{"..."}`, `export { ... }` at the end of the file.
- Components do not import from `harwex-notes-frontend`. The only shared contract is `@hw/harwex-notes-protocol`.
- Comments explain why and name requirement IDs (`TAB-5`, `EX-8`). They are full sentences.
- Peer dependencies are listed in `package.json`; add nothing new without asking.
