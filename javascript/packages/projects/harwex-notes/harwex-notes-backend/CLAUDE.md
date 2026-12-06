# harwex-notes-backend

The tRPC backend of harwex-notes. It reads a folder of notes (the vault) from disk, serves the tree and the files to the app, and saves edits back. It also serves the built app itself. Node + TypeScript, run by `tsx` with no build step.

## Commands

```bash
yarn dev          # tsx watch, port 4001
yarn test         # node:test over src/**/*.test.ts
yarn typecheck
VAULT_PATH=~/notes yarn dev
```

Environment variables (`src/core/env-params.ts`):

- `VAULT_PATH`: the notes folder. Without it the backend copies the sample vault (`sample-vault/sample-vault.ts`) to a temp folder and serves the copy. The copy is removed on exit.
- `STATE_DB_PATH`: the SQLite file for UI state. By default it is `<vault>/.harwex-notes/state.sqlite`, or `:memory:` without a vault.
- `STATIC_DIR`: the built app. By default it is `./static`, which `yarn build:static` in the frontend fills. The folder is git-ignored.
- `PORT`: 4001 by default. The frontend dev server forwards `/api` to this port.

## Layers

Dependencies point one way: `router → service`. `di/container.ts` is the only place that builds the services and wires them together; `index.ts` calls it and starts the HTTP server.

- `core/`: tRPC setup, constants, env, the origin guard. `TContext` is the set of services from the container.
- `di/`: `createContainer` builds every service in order and reads the vault. `test-container.ts` builds the same services on a temp folder for tests.
- `router/`: tRPC procedures. A procedure validates input with a zod schema from `@hw/harwex-notes-protocol` and calls one service method from `ctx`. A procedure holds no logic.
- `service/<name>-service/`: one folder per service with `<name>-service.ts` (the `create<Name>Service(deps)` factory), `<name>-service.types.ts` (the hand-written `T<Name>Service` contract and its deps) and the tests.
- `middleware/`: plain HTTP handlers outside tRPC. `raw-middleware` serves vault files by path under `/api/raw/`. `static-middleware` serves the app with an SPA fallback.

Services and what they depend on:

```
vaultService       the disk: absolute paths, atomic writes, file versions
dataAccessService  ← vaultService: the tree in memory with ids, mutations, sync with the disk, vault rules
dbService          the SQLite file and its migrations
stateService       ← dbService: UI state (tree, node state, settings)
rawService         ← dataAccessService: files by vault path for /api/raw
fsService          ← dataAccessService, stateService, rawService: the fs router operations
searchService      ← dataAccessService: content search
syncService        ← dataAccessService: the folder watcher and the change stream
```

- A service gets other services only through its `deps` and calls their methods. It never imports another service module, types files aside. A rule another service needs (`readFileKind`, `isIgnoredRelativePath`) is a method of the service that owns it.
- A deps field and a container key carry the full name: `rawService: TRawService`, never `raw`.
- A tree change goes through `dataAccessService.mutate(edit)`. It runs under the lock, writes the difference to disk and rolls the tree back when the disk refuses.

## Rules

- Data shapes and zod schemas live in `@hw/harwex-notes-protocol`. A change to the api shape starts there, and the frontend sees it through the same package.
- A mutation returns the full new state (the whole tree), not a delta. The frontend replaces its state with that answer.
- Node ids live only as long as the process. A rename or a move keeps the id, so open tabs follow the node.
- A mutation that answers `void` returns `null` instead: tRPC turns `void` into `never` on the client.
- A user-facing error is a `TRPCError` with a readable message. The app shows the message as is.
- The api has no login. `origin-guard.ts` refuses every request from another origin. Read its comments before you touch CORS or the raw route.
- A vault HTML page runs sandboxed with the origin `"null"`. The raw route answers CORS only for scripts and fonts, so no other page can read vault content as data.
- The state database schema changes only by a new entry at the end of `MIGRATIONS` in `db-service.ts`. Never edit an entry that has shipped.
- A new table with a vault path column goes into `PATH_COLUMNS` in `state-service.ts`. Then a rename, a move or a delete updates that table too.
- The watcher in `sync-service.ts` collects outside changes into batches. A batch of `null` means "something changed, place unknown", and the receiver rescans the whole vault.
- Codes like `SYNC-1`, `HTML-4`, `SRCH-7` in comments are requirement ids of the product. Keep them when you move code.

## Conventions

- Follow `javascript/CLAUDE.md` and the shared conventions of `harwex-notes-frontend/CLAUDE.md`: `T`-prefixed types, `import type` after value imports, named constants with units in the name.
- Imports inside the package end in `.js`.
- A comment on a service type describes the contract for whoever calls it: what the method does, what it answers, what it throws. It never says who calls it, when, or for what ("before the first request", "for tests", "for the tRPC subscription").
- Tests sit next to the file they test as `*.test.ts` and run on `node:test`. A test builds its services with `createTestContainer(seed)`: a real vault in a temp folder and `:memory:` SQLite. It calls `dispose()` afterwards, which removes the folder. To make the disk fail, a test replaces a method of `vaultService`.
- No new dependencies without asking. The server is plain `node:http` through tRPC's standalone adapter, and the database is `node:sqlite`.
