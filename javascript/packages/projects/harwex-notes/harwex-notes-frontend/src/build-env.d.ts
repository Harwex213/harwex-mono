// Filled in by `DefinePlugin` in `rspack.config.mjs`.

// `true` when the bundle was built with `--env mocked`: the app runs on the in-memory api.
declare const __API_MOCKED__: boolean;

// `true` when the bundle was built with `--env v2`: the v2 shell, a browser of the vault.
declare const __APP_V2__: boolean;

// Base URL of the tRPC backend.
declare const __API_URL__: string;
