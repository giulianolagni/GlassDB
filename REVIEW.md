# Review

- Severe means losing or corrupting data, failing to open an existing `.db`, breaking the WAL order (sync before the page write), or publishing untested code.
- Treat a byte layout change made together with its own layout test as severe. CI stays green in that case, so review is the only thing that catches it.
- Every finding cites file and line, and the input or crash point that triggers it.
- When a bug follows a pattern, look for the same pattern elsewhere and report it once with all locations.
- Check that the UI shows only `inspectState()` and `TraceEvent` data, and that new engine dependencies are not a database, B-Tree or SQL parser.
- Skip lockfiles, generated code (`crates/wasm/pkg/`, `web/dist/`) and anything `scripts/check.sh` already verifies.
- Style and naming are a Nit. Report five of those at most.
