# @hw/redux-observable

A scratchpad for investigating how redux-observable 3 behaves on top of plain `redux` 5 (`createStore`, no Redux Toolkit) and RxJS 7.8. Each file answers one question about epics by running it and reading the output.

## Goals

- Answer a concrete "what happens if…" question per experiment (does the reducer see an action before the epic? does an error in one epic kill its siblings?)
- Observability over assertions: `console.log` traces are the primary result
- Keep experiments disposable: a clear trace matters more than reuse

## Layout

Experiments live in `src/`, in numbered folders by topic (`01-basics/`, `02-state/`, ...). Name the file after the question (`ping-pong.test.js`).

## Experiment conventions

The conventions from `../rxjs/CLAUDE.md` apply:

- Every experiment is a `*.test.js` under `node:test`. An async experiment takes `(_, done)` and calls `done()` when the stream it watches has finished.
- Prefix every test and every log line with the same number (`1. reducer - PING`).
- Put the question as a comment above the test.
- Leave an unexplained trace in the file as a comment. An unresolved experiment is still a record.

An uncaught epic error is rethrown by rxjs asynchronously, and node:test then fails the file. Catch it with `config.onUnhandledError` from `rxjs`.

Parent conventions in `javascript/CLAUDE.md` apply.

## Commands

```bash
node --test                                    # run every *.test.js under src/
node --test src/02-state/state.test.js         # run one file (a folder path does not work)
```
