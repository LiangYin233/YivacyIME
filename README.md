# Yivacy IME

Yivacy IME is a privacy-first, offline input engine. Its portable session/model core is written in Rust; the first host is Windows TSF.

## Current implementation milestone

This workspace implements the portable core and its testable boundaries: stable value types and ABI version, the built-in exact-code pinyin profile, an immutable in-memory dictionary, bounded multi-entry beam ranking, a thread-owned `Engine -> Session -> Snapshot` loop, a versioned local pack container, asynchronous SQLite learning with versioned import/export and decay, a JSON harness, TSF key/composition adaptation, a bounded settings IPC contract, and the versioned engine channel that connects the TSF bridge to the engine server, whose input-method algorithm is the library `yivacy-engine`.

The `.yvp` container follows a 64-byte fixed header and a 36-byte aligned section-table contract, with fixed-width little-endian lengths, CRC-32, and an optional source-manifest SHA-256. Its entries payload is deterministic JSONL for fixture-scale development. Rime YAML ingestion, mmap validation, source-manifest verification, and rollback are implemented. The candidate window is a Tauri/WebView2 surface; the full settings UI and the optional reranker remain release-stage work.

On Windows the product runs as three parts with independent build and restart scopes: the engine server process (`yivacy-server.exe`, which links the engine library `yivacy-engine`), the TSF bridge DLL, and the candidate window. See [Three parts, three restart scopes](#three-parts-three-restart-scopes).

## Repository layout

```text
src/                     # the product: three parts plus the shared contract
  server/                # Windows engine host and Named Pipe transport (yivacy-server.exe)
    src/engine_host/      # host assembly, session ownership, and IPC projection
    src/tests.rs          # transport unit tests
  engine/                # the embeddable core facade, plus the inner algorithm crates
    Cargo.toml           #   package `yivacy-engine`: the only engine crate a front end links
    lib.rs tests.rs
    src/                    #   the engine crates: internal, never linked from outside src/engine
      yivacy-runtime/ yivacy-types/ yivacy-profile/ yivacy-input/ yivacy-dict/
      yivacy-model/ yivacy-pack/ yivacy-compile/ yivacy-user/ yivacy-data/
      yivacy-ffi/
  tsf/                   # Windows TSF bridge crate (yivacy_tsf.dll), crate root directly here
  ui/                    # candidate window (Tauri + Vite, its own cargo workspace)
  shared/ipc/            # bounded candidate, settings and engine contracts
  shared/winpipe/        # common Named Pipe framing, deadlines and cancellation
tools/                   # development tools, not part of the product
  yivacy-cli/ yivacy-harness/ yivacy-harness-cli/ xtask/ dev/
tests/fixtures/          # dictionary, harness and golden fixtures
artifacts/               # built product: the single runtime location (git-ignored)
build/                   # local scratch: packs, logs (git-ignored)
```

`src/server` is a Windows process and host: it is a binary-only crate whose direct dependencies include the wire contract, the embeddable core, and the data/pack/learning assembly crates. The engine itself is the library `yivacy-engine`, rooted at `src/engine`: it is platform-neutral — no Windows API, transport, filesystem, or process lifecycle — so it runs, and is tested, without a host. Every algorithm crate under `src/engine/src/` is internal to the core composition, while server owns deployment and IPC adaptation. `src/engine`, `src/server` and `src/tsf` are members of the root cargo workspace; `src/ui` is a separate Tauri workspace. The transport-facing product parts share `yivacy-ipc` for wire values and `yivacy-winpipe` for framed Named Pipe I/O; `cargo xtask check-boundaries` enforces their dependency roles.

## Commands

Requires Rust stable and the pinned offline dependencies in `Cargo.toml` / `Cargo.lock`.

```powershell
cargo fmt --all -- --check
cargo test --workspace --locked --offline
cargo xtask check
cargo xtask check-boundaries
cargo xtask package
cargo xtask package --debug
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
cargo run --package yivacy-cli -- engine status
```

Run the engine server on its own and check that it answers the documented request sequence:

```powershell
cargo run --package yivacy-server -- --pack build\base.yvp --log build\server.log
cargo test --package yivacy-server --bin yivacy-server --locked --offline
cargo test --package yivacy-tsf --lib transport::tests --locked --offline
```

The candidate popup is rendered by Tauri/WebView2 rather than Rust drawing APIs. Build the frontend and check its Windows wrapper with:

```powershell
cd ui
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

On Windows, registration is a separate developer step. Open an elevated PowerShell because the TSF profile/category manager may require administrator access, then register the staged DLL's absolute path:

```powershell
cargo xtask package --debug     # or: cargo build -p yivacy-tsf -p yivacy-cli --locked --offline
$dll = (Resolve-Path .\artifacts\yivacy_tsf.dll).Path
$cli = (Resolve-Path .\artifacts\yivacy.exe).Path
& $cli tsf unregister
& $cli tsf register $dll
& $cli tsf activate
```

`.\tools\dev\bridge.ps1 -Register -Activate` does the same after rebuilding, and it prints the previously registered path when it differs.

Start the candidate UI separately with the helper script. It starts the Vite page when needed and launches the debug Tauri process at the same user integrity level as the TSF host:

```powershell
& .\tools\dev\ui.ps1
```

Do not start the debug window binary directly from an elevated PowerShell. That build expects the Vite page at `http://127.0.0.1:1420/`; the helper waits for that page and uses a limited interactive task when the caller is elevated. The packaged window (`cargo xtask package`, no `--debug`) embeds its page and needs no dev server.

After changing the registered DLL, restart the TSF host (for example, restart `ctfmon.exe` or sign out and back in) before selecting Yivacy. Keep the absolute DLL path unchanged while the profile is enabled.

`cargo run --package yivacy-cli -- tsf activate` switches the current user session to Yivacy Pinyin after registration. A DLL loaded by the TSF host must remain at the registered path while it is enabled. The registration command uses `ITfInputProcessorProfileMgr::RegisterProfile`; it does not modify user dictionaries or learning data.

## Packaged artifacts

`cargo xtask package` builds every part and stages the product into one folder, which is also the single runtime location:

```powershell
cargo xtask package            # release, window embeds its page
cargo xtask package --debug    # same layout, debug profile
```

```text
artifacts/
  yivacy-server.exe          # Windows engine server: links yivacy-engine
  yivacy_tsf.dll             # Windows TSF bridge (register this absolute path)
  yivacy-ui.exe    # candidate window (page embedded in release)
  yivacy.exe                 # CLI: tsf register|unregister|activate, engine status|stop, dictionaries
  install.ps1                # generated register/install/run script for exactly this build
  manifest.json              # profile, build time, git head, per-file size and SHA-256, channel protocol versions
```

Every package run also writes `install.ps1`, which is the script the folder is meant to be used through:

```powershell
.\artifacts\install.ps1              # register and activate this build
.\artifacts\install.ps1 -Install     # install/update under %LOCALAPPDATA%\YivacyIME\bin
.\artifacts\install.ps1 -Unregister  # remove the profile and product-owned registry keys
```

`-Install` copies the package into `bin\` and registers that single directory, and an update replaces its files in place, so no earlier build stays installed or registerable. The TSF DLL is mapped into ctfmon and into every host process that uses the input method, and a mapped file can be renamed but not overwritten: the previous copy is moved aside as `<name>.retired`, the new copy takes its place, and the retired files are deleted once the TSF host has been restarted (the next install run retries anything a host still holds). Version folders written by older installers under `bin\versions\` are removed the same way; restart applications that were using the input method to release them.

The script source lives in [`tools/packaging/install.ps1`](tools/packaging/install.ps1); the packaged copy only adds a header naming the build (profile, UTC time, git head) so a folder that was copied elsewhere still says which build it holds.

For diagnostics, the packaged binaries can still be run directly:

```powershell
.\artifacts\yivacy-server.exe --log build\server.log     # 1. engine server
.\artifacts\yivacy-ui.exe                      # 2. candidate window
.\artifacts\yivacy.exe engine status                     # is the server answering?
```

The four files are self-contained: the release window needs no Vite server, and the bridge needs no cargo target directory. `manifest.json` records the channel protocol versions by reading them from `src/shared/ipc`, so a version bump shows up in the packaged product instead of drifting silently. The development scripts (`tools\dev\*.ps1`) stage their own debug artifact into the same folder and run it from there; `tools\dev\status.ps1` marks any file that was staged after the last package.

## Three parts, three restart scopes

The Windows product is three processes and libraries that compile and restart independently. Each one talks to the others only through versioned contracts in `src/shared/ipc`.

| Part | Built from | Change it and restart | Left running |
| --- | --- | --- | --- |
| Engine server | `src/server` (`yivacy-server.exe`) + `src/engine` | `.\tools\dev\server.ps1` | `ctfmon`, the bridge DLL, the candidate window |
| TSF bridge | `src/tsf` (`yivacy_tsf.dll`) | `.\tools\dev\bridge.ps1` (+ TSF host restart) | the server process, the candidate window |
| Candidate window | `src/ui` (Tauri/WebView2) | Vite HMR, or `.\tools\dev\ui.ps1` | the server process, `ctfmon`, the bridge DLL |

- `.\tools\dev\server.ps1` rebuilds, stages, and restarts the server and the engine library it links. Engine crates (`yivacy-engine` and the inner crates it composes: `yivacy-runtime`, `yivacy-dict`, `yivacy-model`, ...) only ever load into this process, so ranking, segmentation, packs, and profiles change without touching the TSF host.
- `.\tools\dev\bridge.ps1` rebuilds the bridge and stages it as `artifacts\yivacy_tsf.dll`. The bridge is the only part that needs a TSF host restart, because Windows keeps the DLL mapped in `ctfmon.exe` and in every host application; the script lists the processes that still hold it when staging fails.
- `.\tools\dev\ui.ps1` rebuilds, stages, and restarts only the candidate window. TypeScript, CSS, and HTML changes apply through Vite HMR without any restart.
- `.\tools\dev\status.ps1` reports which build of each part is live: the staged files with their manifest, server pid and start time, the registered bridge DLL, the window process, the Named Pipe endpoints, and the backend's own status response.
- `cargo run --package yivacy-cli -- engine status|stop` queries or stops the server over the engine Named Pipe.

The TSF bridge starts the packaged engine server and candidate window from the registered DLL directory when the profile is activated. The server listens on `\\.\pipe\YivacyIme.Engine.v2`: TSF clients use it for input, and the settings UI uses it directly to apply configuration. The single-instance UI listens on `\\.\pipe\YivacyIme.Ui.v2`, and each TSF text service connects to it independently. The UI routes candidate clicks and viewport reports back to the connection that owns the displayed context. Hidden snapshots and disconnections from other contexts leave the current candidate surface alone.

Both pipes carry bounded length-prefixed JSON. Engine connections start with a versioned greeting and process one request/response at a time. An input request has one deadline covering lock acquisition, frame writes and frame reads; a failed exchange closes the connection before reconnecting. Candidate snapshots are sent on a background writer so a slow UI cannot block a TSF keyboard callback. The candidate window stays hidden until it receives a visible snapshot.

Applying settings validates the requested dictionaries, saves the configuration, and replaces the engine host on its owning thread. The server assigns an increasing configuration generation. Failed validation preserves the running engine and saved settings. After a successful replacement, existing TSF connections must greet the new host and attach fresh sessions, using the same composition fallback as an engine restart. The server loads the saved configuration on startup; TSF launchers only provide its data directory.

See [communication JSON examples](docs/communication-json.md) for both Named Pipe channels and the WebView/Rust bridge, with a [machine-readable example collection](docs/communication-json.json).

When the server is unavailable, the bridge claims no keys: input passes to the host application, and a composition that was open is ended by inserting its pending pre-edit text verbatim.

`.\tools\dev\windows-tsf-smoke.ps1` is the end-to-end acceptance run: it opens a minimal WinForms host, activates the profile, types a key sequence, and reports what the host document, the candidate window, and the loaded DLL did. It verifies the runtime auto-start path and writes the JSON report and bridge log into `build\`.

## Ignore rules

Build and runtime output is ignored per part, so a fresh clone only carries sources:

| File | Covers |
| --- | --- |
| `.gitignore` | the workspace `target/`, local `*.log`/`*.tmp` output, editor and Windows noise |
| `src/ui/.gitignore` | `node_modules/`, the Vite `dist/`, and the Tauri target/gen/icons folders |
| `artifacts/.gitignore` | the whole packaged product (rebuild it with `cargo xtask package`) |
| `build/.gitignore` | the local scratch folder: packs, engine/bridge logs, smoke reports |

Scripts that are worth keeping live in `tools/dev/`, not in `build/`.

## Dependency seams

- `yivacy-ipc` holds versioned wire values, pipe names and frame bounds. `yivacy-winpipe` provides the shared framing, I/O deadlines and cancellation used by all three parts.
- `yivacy-engine` is the embeddable, platform-neutral input core: its public surface is `Engine`/`Session` plus core actions, snapshots, candidates, and learning traits. It does not depend on IPC, paths, pack files, SQLite, process control, or Windows APIs. The host loads a dictionary and creates one session per input context.
- `yivacy-server` owns `src/server/src/engine_host`, the service-side composition layer. It loads data and packs, opens the learning store, owns all live sessions and client/context ownership, projects core snapshots onto `yivacy-ipc`, and controls ordered shutdown. Its Named Pipe transport is in `src/server/src/server.rs`; its tests live in `src/server/src/tests.rs`.
- `yivacy-tsf` links the wire contract and pipe transport while keeping algorithm state in the server. The settings window links IPC, pipe transport and local data tools; runtime configuration goes directly to the server.
- `yivacy-ipc` is an adapter contract: internal `Snapshot`/`Action` values are converted to `SessionView`/`EngineAction` in the server host, so the core does not know the wire format.
- `cargo xtask check-boundaries` verifies that the core facade only links its runtime/type dependencies, the server links the explicit host-assembly crates, the window links only IPC and data tools, the server stays a binary, and the core remains platform-neutral.

## Architectural boundaries

- `yivacy-types`, `yivacy-profile`, `yivacy-input`, `yivacy-dict`, `yivacy-model`, `yivacy-runtime`, and `yivacy-engine` contain no Windows APIs; the only platform branch anywhere in `src/engine` is `yivacy-pack`'s `#[cfg(windows)]` atomic replacement, which uses `MoveFileExW` where the standard library has no equivalent.
- The pack loader validates supported format versions, arithmetic bounds, aligned non-overlapping sections, UTF-8, row count, and per-section CRC before exposing dictionary entries. File loading uses a read-only memory map and can try verified pack paths in priority order for rollback.
- `yivacy-runtime` pins one session to its creating thread, produces revision-checked immutable snapshots, and only emits learning events for successful explicit commits; the user store applies a decayed in-memory ranking bonus and persists updates asynchronously without blocking input.
- `yivacy-engine` is the input method as an embeddable library: it accepts an in-memory dictionary, creates thread-affine sessions, processes actions, and emits immutable snapshots and commit results. Pack loading, data roots, learning persistence, IPC projection, and service shutdown live outside the core.
- `yivacy-server` is the process host in front of that library: its private `engine_host` loads the configured dictionary, owns every live session, adapts IPC values, enforces client/context ownership, and drains learning storage before acknowledging shutdown. The server owns Named Pipe lifecycle and process control; it does not put algorithm logic into the core.
- `yivacy-ffi` exposes opaque engine/session handles, fixed-width status values, UTF-16 snapshot/candidate views, and catches panics at exported operations. Its C header is [`yivacy_ffi.h`](src/engine/src/yivacy-ffi/include/yivacy_ffi.h).
- `yivacy-tsf` contains the Windows COM class factory, text-service activation contract, registration routines, module lifetime counters, per-context key sinks, synchronous edit sessions, and the engine client. It does not draw the candidate UI and owns no algorithm state.
- `yivacy-tsf` exposes a platform-neutral key policy and view adapter; the Windows adapter attaches one backend session per document context, applies immutable UTF-16 composition and commit updates, and returns the key to the host whenever the backend cannot answer. `OnTestKeyDown` answers from cached state without an inter-process round trip.
- `yivacy-ipc::settings` validates the versioned settings request envelope, deadlines, request ids, and path aliases before a platform transport schedules work.
- The JSON harness and core unit suite run without network access or launching a host application.

The learning recovery suite covers schema rejection, queue saturation, export/import replacement, and SQLite lock errors:

```text
cargo test -p yivacy-user --features recovery-tests --locked --offline
```

CI runs the portable workspace suite plus the Windows TSF target check.
