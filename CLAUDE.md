# GlassDB

A database engine in Rust, with a native CLI and a WebAssembly build that powers the X-Ray view in the browser. `ARCHITECTURE.md` covers the file formats, write path, recovery and telemetry; read the matching section before changing any of them.

## Commands

```sh
bash scripts/check.sh              # fmt, clippy, tests, release WASM and web build; CI runs the same script

cargo test -p glassdb-engine wal   # a single group of tests
wasm-pack build crates/wasm --target web --release   # before any command in web/, which imports the generated package
```

On Windows, run the scripts from Git Bash.

The E2E tests are slower, so `check.sh` leaves them out, but CI requires them. They use the production build, so run `check.sh` first:

```sh
cd web
npx playwright install chromium    # first time only
npm run test:e2e
```

## Decisions the code does not explain

- **The binary format is frozen at version 1** (`ARCHITECTURE.md`, sections 2 and 3). Changing an offset, size, endianness or record type stops existing databases from opening. If a layout test fails, fix the code, not the test: changing both together leaves CI green with an incompatible format. Agree on any format change with the maintainer first.
- **A `dirty` page reaches the `.db` file only after its WAL frame has been through `sync()`.** Otherwise a power loss leaves a change in the file that recovery cannot redo.
- **The log is NO-STEAL and redo-only.** Uncommitted pages stay in the transaction's memory (`overlay.rs`) until the `sync()` of the `COMMIT`. There is no undo, so a page that leaked earlier could not be rolled back.
- **`engine` compiles to `wasm32-unknown-unknown` and does all I/O through `StorageBackend` and `WalBackend`.** The browser runs the same engine; direct file access breaks that build and bypasses fault injection.
- **`engine` uses no database, B-Tree or SQL parser crates.** Writing those parts from scratch is the point of the project.
- **`DbConfig` always accepts `max_keys_per_node` and `buffer_pool_capacity`.** Small values make splits and evictions visible on the web without changing the 4096-byte pages. The `max_keys_per_node` stored at creation wins on reopen, because the tree on disk already follows that limit.
- **Production code returns `Result<T, GlassError>` instead of calling `unwrap()`.** A panic in WASM kills the browser session.
- **The UI shows only what comes from `inspectState()` and `TraceEvent`.** The X-Ray exists to show the real engine; state computed in the frontend could drift from it unnoticed.
- **The look is dark, technical and restrained**, with a monospace font for hex, SQL and LSNs, because the screen is already dense with data.

## When a task is done

- `scripts/check.sh` passes, and so do the E2E tests if the change affects `web/` or `crates/wasm`.
- New behavior has a test. If it involves writes, add a case to `wal/crash_tests.rs`, because only a simulated crash reveals durability bugs.
- `CHANGELOG.md` describes what changes for users.
- The work is on a branch with a PR, using Conventional Commits.

Pushing to `main`, tags, releases and merges are left to the maintainer: `main` publishes the site, and a `v*.*.*` tag publishes binaries that cannot be recalled once downloaded.
