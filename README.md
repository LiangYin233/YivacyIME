# Yivacy IME

Yivacy IME is a privacy-first, offline input engine. Its portable session/model core is written in Rust; the first host is Windows TSF.

## Current implementation milestone

This workspace implements the portable M2 core and the testable M3 boundaries in [`06-实施任务与验收清单`](.agents/06-实施任务与验收清单.md): stable value types and ABI version, built-in exact-code profiles, an immutable in-memory dictionary, bounded multi-entry beam ranking, a thread-owned `Engine -> Session -> Snapshot` loop, a versioned local pack container, asynchronous SQLite learning with versioned import/export and decay, a JSON harness, TSF key/composition adaptation, and a bounded settings IPC contract.

The `.yvp` container follows a 64-byte fixed header and a 36-byte aligned section-table contract, with fixed-width little-endian lengths, CRC-32, and an optional source-manifest SHA-256. Its entries payload is deterministic JSONL for fixture-scale development. Rime YAML ingestion, mmap validation, source-manifest verification, and rollback are implemented. The candidate window is a Tauri/WebView2 surface; the full settings UI, local transport, and optional reranker remain release-stage work.

## Commands

Requires Rust stable and the pinned offline dependencies in `Cargo.toml` / `Cargo.lock`.

```powershell
cargo fmt --all -- --check
cargo test --workspace --locked --offline
cargo xtask check
cargo xtask test-core
cargo xtask test-core --golden
cargo xtask tsf-harness --script tests/fixtures/empty.json
cargo xtask tsf-harness --tsf-script tests/fixtures/tsf-basic.json
cargo xtask tsf-harness --script tests/fixtures/basic.json
cargo xtask benchmark --sizes 100k,500k,1m
cargo xtask compatibility --hosts win32,wpf,winui,chromium,office
cargo xtask tsf-harness --script tests/fixtures/golden.json
cargo xtask build-pack
cargo xtask build-win
```

The candidate popup is rendered by Tauri/WebView2 rather than Rust drawing APIs. Build the frontend and check its Windows wrapper with:

```powershell
cd tools/yivacy-candidate-ui
npm install
npm run build
cargo check --manifest-path src-tauri/Cargo.toml --target x86_64-pc-windows-msvc
```

Check and import a JSONL fixture dictionary:

```powershell
cargo run --package yivacy-cli -- dict check tests/fixtures/dictionary.jsonl
cargo run --package yivacy-cli -- dict import-jsonl tests/fixtures/dictionary.jsonl build/base.yvp
cargo run --package yivacy-cli -- pack verify build/base.yvp
cargo run --package yivacy-cli -- pack inspect build/base.yvp
cargo run --package yivacy-cli -- user export build/user.db build/user-export.json
cargo run --package yivacy-cli -- user import build/user.db build/user-export.json
```

Check and import the supported Rime dictionary subset. YAML is parsed only by
the build-time importer; the generated pack is what the runtime reads:

```powershell
cargo run --package yivacy-cli -- dict check tests/fixtures/rime --profile pinyin --strict
cargo run --package yivacy-cli -- dict import-rime tests/fixtures/rime --profile pinyin --out build/rime.yvp
cargo run --package yivacy-cli -- pack verify build/rime.yvp
cargo run --package yivacy-cli -- pack verify build/rime.yvp --source build/rime.manifest.json
```

The portable golden harness runs without starting TSF. The CLI emits only success/error codes and aggregate counts; fixture input text stays inside the local process:

```powershell
cargo run --package yivacy-harness-cli -- --script tests/fixtures/basic.json
```

On Windows, registration is a separate developer step. Open an elevated PowerShell because the TSF profile/category manager may require administrator access, then register the DLL's absolute path:

```powershell
cargo build --target x86_64-pc-windows-msvc --target-dir target\tsf-final -p yivacy-tsf -p yivacy-cli --locked --offline
$dll = (Resolve-Path .\target\tsf-final\x86_64-pc-windows-msvc\debug\yivacy_tsf.dll).Path
$cli = (Resolve-Path .\target\tsf-final\x86_64-pc-windows-msvc\debug\yivacy.exe).Path
& $cli tsf unregister
& $cli tsf register $dll
& $cli tsf activate
Start the candidate UI separately with the helper script. It starts the Vite page when needed and launches the debug Tauri process at the same user integrity level as the TSF host:

```powershell
& .\tools\yivacy-candidate-ui\start-candidate.ps1
```

Do not start `src-tauri\target\debug\yivacy-candidate-ui.exe` directly from an elevated PowerShell. The debug Tauri binary expects the Vite page at `http://127.0.0.1:1420/`; the helper waits for that page and uses a limited interactive task when the caller is elevated.
```

After changing the registered DLL, restart the TSF host (for example, restart `ctfmon.exe` or sign out and back in) before selecting Yivacy. Keep the absolute DLL path unchanged while the profile is enabled.

`cargo run --package yivacy-cli -- tsf activate` switches the current user session to Yivacy Pinyin after registration. A DLL loaded by the TSF host must remain at the registered path while it is enabled. The registration command uses `ITfInputProcessorProfileMgr::RegisterProfile`; it does not modify user dictionaries or learning data.

## Architectural boundaries

- `yivacy-types`, `yivacy-profile`, `yivacy-input`, `yivacy-dict`, `yivacy-model`, `yivacy-pack`, and `yivacy-runtime` contain no Windows APIs.
- The pack loader validates supported format versions, arithmetic bounds, aligned non-overlapping sections, UTF-8, row count, and per-section CRC before exposing dictionary entries. File loading uses a read-only memory map and can try verified pack paths in priority order for rollback.
- `yivacy-runtime` pins one session to its creating thread, produces revision-checked immutable snapshots, and only emits learning events for successful explicit commits; the user store applies a decayed in-memory ranking bonus and persists updates asynchronously without blocking input.
- `yivacy-ffi` exposes opaque engine/session handles, fixed-width status values, UTF-16 snapshot/candidate views, and catches panics at exported operations. Its C header is [`yivacy_ffi.h`](crates/yivacy-ffi/include/yivacy_ffi.h).
- `yivacy-tsf` contains the Windows COM class factory, text-service activation contract, registration routines, module lifetime counters, per-context key sinks, and synchronous edit sessions. It does not draw the candidate UI.
- `yivacy-tsf` exposes a platform-neutral key/composition bridge; the Windows adapter routes each context through its own core session and applies immutable UTF-16 composition and commit updates without reimplementing core state. A failed edit session restores the checkpoint and returns the key to the host.
- `yivacy-settings` validates the versioned settings IPC request envelope, candidate snapshots/actions, deadlines, request ids, and path aliases before a platform transport schedules work.
- The JSON harness and core unit suite run without network access or launching a host application.

The learning recovery suite covers schema rejection, queue saturation, export/import replacement, and SQLite lock errors:

```text
cargo test -p yivacy-user --features recovery-tests --locked --offline
```

See [the design index](.agents/00-Yivacy-IME-方案续编索引.md) and [the implementation acceptance checklist](.agents/06-实施任务与验收清单.md) for the milestone boundaries and evidence requirements. CI runs the portable workspace suite plus the Windows TSF target check.
