# Changelog

All notable changes to GlassDB are documented in this file. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- This changelog.

## [1.0.0] - 2026-12-27

First public release.

### Added

- GitHub Pages and Release workflows.
- Release documentation.

## [0.8.0] - 2026-12-27

### Added

- WAL timeline and crash/recovery flow in the web X-Ray.
- Four guided presets.
- Playwright end-to-end tests.

## [0.7.0] - 2026-12-27

### Added

- LRU buffer pool panel, 4 KB disk page map and 4096-byte hex inspector in the web X-Ray.

## [0.6.0] - 2026-12-27

### Added

- SQL console, `TraceEvent` time-travel and interactive SVG B+Tree in the web X-Ray.

## [0.5.0] - 2026-12-27

### Added

- Native REPL CLI with benchmarks.

### Changed

- Optimized the WASM bridge.

## [0.4.0] - 2026-12-27

### Added

- Mini-SQL parser and executor.
- `TraceEvent` bus, state inspection and hex inspection.

## [0.3.0] - 2026-12-27

### Added

- Write-ahead log with CRC32, ACID transactions and crash recovery.
- Fault injector and crash tests.

## [0.2.0] - 2026-12-26

### Added

- On-disk B+Tree with splits, range scans and deletes.
- Invariant checks and oracle fuzz tests.

## [0.1.0] - 2026-12-26

### Added

- `StorageBackend` abstraction, 4 KB pager with freelist and LRU buffer pool.

## [0.0.1] - 2026-12-26

### Added

- Workspace bootstrap, WASM bridge, web app and CI.

[Unreleased]: https://github.com/giulianolagni/GlassDB/compare/v1.0.0...HEAD
[1.0.0]: https://github.com/giulianolagni/GlassDB/compare/v0.8.0...v1.0.0
[0.8.0]: https://github.com/giulianolagni/GlassDB/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/giulianolagni/GlassDB/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/giulianolagni/GlassDB/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/giulianolagni/GlassDB/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/giulianolagni/GlassDB/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/giulianolagni/GlassDB/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/giulianolagni/GlassDB/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/giulianolagni/GlassDB/compare/v0.0.1...v0.1.0
[0.0.1]: https://github.com/giulianolagni/GlassDB/releases/tag/v0.0.1
