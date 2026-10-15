# Yivacy IME

Yivacy IME is a privacy-first, offline input engine. Its portable session/model core is written in Rust; the first host is Windows TSF.

## Current implementation milestone

This workspace implements the portable core and its testable boundaries: stable value types and ABI version, built-in full-Pinyin input, an immutable in-memory dictionary, bounded multi-entry beam ranking, a thread-owned `Engine -> Session -> Snapshot` loop, a versioned local pack container, asynchronous SQLite learning with versioned import/export and decay, a JSON harness, TSF key/composition adaptation, and versioned engine and candidate channels.

The `.yvp` container follows a 64-byte fixed header and a 36-byte aligned section-table contract, with fixed-width little-endian lengths, CRC-32, and an optional source-manifest SHA-256. Its current entries payload is deterministic JSONL. Entries retain canonical syllables so `xian` and `xi an` remain distinct readings; literal shortcut codes are tagged separately. A standalone tool under `tools/` imports the supported Rime YAML subset into YVP packs; the runtime reads those packs. mmap validation, source-manifest verification, and rollback are implemented. The candidate window is a Tauri/WebView2 surface.

On Windows the product runs as three parts with independent build and restart scopes: the engine server process (`yivacy-server.exe`, which links the engine library `yivacy-engine`), the TSF bridge DLL, and the candidate window. See [Three parts, three restart scopes](#three-parts-three-restart-scopes).

## Repository layout

```text
src/                     # the product: three parts plus the shared contract
  server/                # Windows process entry and Named Pipe transport (yivacy-server.exe)
    src/server.rs         # framed IPC routing and host/session ownership
    src/engine_host/       # backend composition and protocol projection
    src/tests.rs          # transport unit tests
  engine/                # the portable engine facade
    Cargo.toml           #   package `yivacy-engine`: the host-facing engine facade
    lib.rs tests.rs
    src/                    #   engine implementation crates
      yivacy-runtime/ yivacy-types/ yivacy-pinyin/ yivacy-input/ yivacy-dict/
      yivacy-model/ yivacy-pack/ yivacy-compile/ yivacy-user/ yivacy-data/
      yivacy-ffi/
  tsf/                   # Windows TSF bridge crate (yivacy_tsf.dll), crate root directly here
  ui/                    # candidate window (Tauri + Vite, its own cargo workspace)
  shared/ipc/            # bounded candidate and engine contracts; optional transport facade
  shared/winpipe/        # common Named Pipe framing, deadlines and cancellation
tools/                   # development tools, not part of the product
  yivacy-cli/ yivacy-harness/ yivacy-harness-cli/ yivacy-rime-import/ xtask/ dev/
  dev/import-rime.ps1    # PowerShell entry point for Rime validation and import
tests/fixtures/          # dictionary, harness and golden fixtures
artifacts/               # built product: the single runtime location (git-ignored)
build/                   # local scratch: packs, logs (git-ignored)
```

`src/server` is the Windows host process with only two direct dependencies: the engine facade and the IPC/transport facade. It owns host/session routing, Named Pipe I/O, process lifecycle, and selection of the user data directory. `yivacy-engine`, rooted at `src/engine`, contains the portable engine and its data, dictionary, pack, and learning components; it receives a data path from its host and does not depend on the IPC contract or choose a user-specific location. Engine implementation crates live under `src/engine/src/`. `src/engine`, `src/server` and `src/tsf` are members of the root Cargo workspace; `src/ui` is a separate Tauri workspace. `yivacy-winpipe` contains the Named Pipe I/O implementation; `yivacy-ipc` optionally re-exports it for the server. `cargo xtask check-boundaries` enforces these dependency roles.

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
the tool under `tools/`; the generated pack is what the runtime reads:

```powershell
cargo run --offline --locked --package yivacy-cli -- dict check tests/fixtures/rime --strict
cargo run --offline --locked --package yivacy-cli -- dict import-rime tests/fixtures/rime --out build/rime.yvp
.\tools\dev\import-rime.ps1 check tests/fixtures/rime -Strict
.\tools\dev\import-rime.ps1 import tests/fixtures/rime -OutputPack build/rime.yvp
cargo run --package yivacy-cli -- pack verify build/rime.yvp
cargo run --package yivacy-cli -- pack verify build/rime.yvp --source build/rime.manifest.json
```

The portable golden harness runs without starting TSF. The CLI emits only success/error codes and aggregate counts; fixture input text stays inside the local process:

```powershell
cargo run --package yivacy-harness-cli -- --script tests/fixtures/basic.json
```

Evaluate complete candidate matches and actual commits against the real dictionary:

```powershell
cargo run --release --locked --offline -p yivacy-harness-cli -- --evaluate tests/fixtures/decoder-sentences.json --pack assets/dictionary/yivacyime.yvp --report build/sentence-evaluation.json
```

The evaluation runs without an external language model by default. To compare a
local Octagram model, add `--gram G:\path\to\model.gram`.

Add `--incremental` to refresh after every input character and measure the typing path.
Reports include Top-1/3/5, complete-match recall, commit accuracy, pack/index startup
times, refresh latency percentiles, and per-case candidates. Reports contain the
supplied test text and stay local. The authored fixture is a regression set. For
separate corpus calibration and evaluation, `tools/dev/prepare-evaluation.py`
extracts disjoint page-based splits from a local Chinese Wikipedia XML shard and
records case hashes, source attribution, dependency versions, and label limits.
Its pinyin labels are generated automatically; a supplied pre-trained model may
have seen the original corpus.

`tools/dev/stage-dictionary.py` stages the TextData Rime dictionaries, applies
single-character reading priors from source frequency counts, and marks poetry
initial codes as literal shortcuts. Import the staged files with
`tools/dev/import-rime.ps1`; provenance and generated data belong under `build/`.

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

For live frontend development, run `npm run tauri dev` from `src/ui`; Tauri starts the Vite server and applies frontend changes through HMR. To stage an embedded debug window that can connect to the TSF host, use the helper script:

```powershell
& .\tools\dev\ui.ps1 -Build
```

The helper embeds the frontend in the staged executable and, when elevated, starts it through a limited interactive task so it runs at the TSF host's integrity level. Without `-Build`, it stages the existing debug executable. A window launched directly from a `cargo tauri dev` build expects the Vite page at `http://127.0.0.1:1420/`. The packaged window (`cargo xtask package`, no `--debug`) also embeds its page and needs no dev server.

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
  yivacyime.yvp              # default dictionary loaded by the engine server
  LICENSES                   # dictionary source license notices
  yivacy_tsf.dll             # Windows TSF bridge (register this absolute path)
  yivacy-ui.exe    # candidate window (page embedded in release)
  yivacy.exe                 # CLI: tsf register|unregister|activate, engine status|stop, dictionaries
  install.ps1                # generated register/install/run script for exactly this build
  manifest.json              # profile, build time, git head, per-file size and SHA-256
```

The package loads `yivacyime.yvp` beside the server as its default dictionary. Installed dictionaries are added on top of it, while an explicitly selected `--pack` remains an override. The verified pack and its `LICENSES` file live together in `assets/dictionary/`; packaging copies both into `artifacts/` and the installed runtime, and records their hashes in the package manifest.

Octagram language models are optional local resources and are not included in
the default package. New profiles start with no model selected. To import a
local model and enable it, pass its path to the CLI or use the model controls in
settings:

```powershell
.\artifacts\yivacy.exe model import G:\path\to\model.gram --data-dir C:\absolute\profile --enable
```

Current-composition selections contribute context to the remaining words.
Committing the complete composition resets immediate context; learned word and
phrase preferences remain in the local profile.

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

The packaged runtime is self-contained: the release window needs no Vite server, and the bridge needs no cargo target directory. `manifest.json` records the Git head, build time, and hashes of packaged files. The development scripts (`tools\dev\*.ps1`) stage their own debug artifact into the same folder and run it from there; `tools\dev\status.ps1` marks any file that was staged after the last package.

## Three parts, three restart scopes

The Windows product is three processes and libraries that compile and restart independently. Each one talks to the others through the shared contracts in `src/shared/ipc` and ships together as one runtime.

| Part | Built from | Change it and restart | Left running |
| --- | --- | --- | --- |
| Engine server | `src/server` (`yivacy-server.exe`) + `src/engine` | `.\tools\dev\server.ps1` | `ctfmon`, the bridge DLL, the candidate window |
| TSF bridge | `src/tsf` (`yivacy_tsf.dll`) | `.\tools\dev\bridge.ps1` (+ TSF host restart) | the server process, the candidate window |
| Candidate window | `src/ui` (Tauri/WebView2) | `npm run tauri dev` for Vite HMR, or `.\tools\dev\ui.ps1 -Build` to stage an embedded build | the server process, `ctfmon`, the bridge DLL |

- `tools/dev/server.ps1` rebuilds, stages, and restarts the server and its engine facade. Runtime and model changes take effect with that process restart; the TSF host stays loaded.
- `.\tools\dev\bridge.ps1` rebuilds the bridge and stages it as `artifacts\yivacy_tsf.dll`. The bridge is the only part that needs a TSF host restart, because Windows keeps the DLL mapped in `ctfmon.exe` and in every host application; the script lists the processes that still hold it when staging fails.
- `.\tools\dev\ui.ps1 -Build` rebuilds, stages, and restarts only the embedded candidate window; without `-Build` it stages the existing debug executable. Use `npm run tauri dev` from `src/ui` for Vite HMR during frontend iteration.
- `.\tools\dev\status.ps1` reports which build of each part is live: the staged files with their manifest, server pid and start time, the registered bridge DLL, the window process, the Named Pipe endpoints, and the backend's own status response.
- `cargo run --package yivacy-cli -- engine status|stop` queries or stops the server over the engine Named Pipe.

The TSF bridge starts the packaged engine server and candidate window from the registered DLL directory when the profile is activated. The server listens on `\\.\pipe\YivacyIme.Engine`: TSF clients use it for input, and the settings UI uses it directly to apply configuration. The single-instance UI listens on `\\.\pipe\YivacyIme.Ui`, and each TSF text service connects to it independently. The engine serves one active session globally; a successful attach transfers ownership to that client connection. The UI routes candidate actions and viewport reports to the current owning connection.

Both pipes carry bounded length-prefixed JSON. Engine connections start with a greeting and process one request/response at a time. The TSF sends edit requests to update the pre-edit immediately while retaining the previous candidates as disabled; the first letter of a new composition triggers an immediate candidate refresh, and later edits refresh after 150 ms without another edit. Enter, candidate numbers, and clicks cannot commit the retained candidates while a refresh is pending. Engine requests have one deadline covering lock acquisition, frame writes and frame reads. The default request timeout is 5,000 ms, and `YIVACY_ENGINE_TIMEOUT_MS` can override it from 1 to 5,000 ms; foreground key routing also has a 5,000 ms budget. A timed-out candidate refresh commits the current pre-edit literally and closes the connection before reconnecting. Candidate snapshots are sent on a background writer so a slow UI cannot block a TSF keyboard callback. The candidate window stays hidden until it receives a visible snapshot.

Applying settings validates the requested dictionaries, saves the configuration, and replaces the engine host on its owning thread. The server assigns an increasing configuration generation. Failed validation preserves the running engine and saved settings. After a successful replacement, existing TSF connections must greet the new host and attach fresh sessions, using the same composition fallback as an engine restart. The server loads the saved configuration on startup; TSF launchers only provide its data directory.

See the [Yivacy communication protocol Skill](.agents/skills/yivacy-communication-protocol/SKILL.md), its [protocol examples](.agents/skills/yivacy-communication-protocol/references/protocol-examples.md), and the [machine-readable example collection](.agents/skills/yivacy-communication-protocol/references/protocol-examples.json).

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

- `yivacy-ipc` holds versioned wire values, pipe names and frame bounds. Its optional `transport` feature re-exports `yivacy-winpipe` for the server; the bridge and window use the transport crate directly.
- `yivacy-engine` is the embeddable, platform-neutral facade: it exports `Engine`/`Session` and the portable data, dictionary, pack, and learning primitives. It has no wire-protocol or host-process dependency.
- Host processes select the user data directory in `src/shared/host_data.rs` and pass it into `DataRoot`; engine data code only manages the supplied path.
- `tools/yivacy-rime-import` owns build-time Rime YAML parsing and manifest generation; `tools/dev/import-rime.ps1` provides its PowerShell workflow. The engine dictionary crate contains runtime dictionary values only.
- `yivacy-server` owns `src/server/src/engine_host`, which composes data and packs, opens the learning store, owns live sessions and client/context ownership, projects snapshots onto `yivacy-ipc`, and controls ordered shutdown. The server also owns Named Pipe I/O and process lifecycle.
- `yivacy-tsf` links the wire contract and pipe transport while keeping algorithm state in the server. The settings window links IPC, pipe transport and local data tools; runtime configuration goes directly to the server.
- `yivacy-ipc` is an adapter contract: internal `Snapshot`/`Action` values are converted to `SessionView`/`EngineAction` in the server's host layer, so the engine does not know the wire format.
- `cargo xtask check-boundaries` verifies the server's two direct dependencies, the engine facade's portable component dependencies, the window's allowed contracts/data tools, and the absence of platform-specific engine dependencies.

## Architectural boundaries

- `yivacy-types`, `yivacy-pinyin`, `yivacy-input`, `yivacy-dict`, `yivacy-model`, `yivacy-runtime`, and `yivacy-engine` contain no Windows APIs; the only platform branch anywhere in `src/engine` is `yivacy-pack`'s `#[cfg(windows)]` atomic replacement, which uses `MoveFileExW` where the standard library has no equivalent.
- The pack loader validates supported format versions, arithmetic bounds, aligned non-overlapping sections, UTF-8, row count, and per-section CRC before exposing dictionary entries. File loading uses a read-only memory map and can try verified pack paths in priority order for rollback.
- `yivacy-runtime` pins one session to its creating thread, produces immutable views of the current session state, and only emits learning events for successful explicit commits; the user store applies a decayed in-memory ranking bonus and persists updates asynchronously without blocking input.
- `yivacy-engine` is the portable host-facing facade. Its `yivacy-runtime` core accepts an in-memory dictionary, creates thread-affine sessions, processes actions, and emits immutable snapshots and commit results.
- `yivacy-server` composes data roots, verified packs, learning storage, IPC adaptation, session ownership, Named Pipe I/O, and process lifecycle; its production manifest directly links only `yivacy-engine` and `yivacy-ipc`.
- `yivacy-ffi` exposes opaque engine/session handles, fixed-width status values, UTF-16 snapshot/candidate views, and catches panics at exported operations. Its C header is [`yivacy_ffi.h`](src/engine/src/yivacy-ffi/include/yivacy_ffi.h).
- `yivacy-tsf` contains the Windows COM class factory, text-service activation contract, registration routines, module lifetime counters, the active context's key sink, synchronous edit sessions, and the engine client. It does not draw the candidate UI and owns no algorithm state.
- `yivacy-tsf` exposes a platform-neutral key policy and view adapter; the Windows adapter keeps one active document context and one backend session, applies immutable UTF-16 composition and commit updates, and returns the key to the host whenever the backend cannot answer. `OnTestKeyDown` answers from cached state without an inter-process round trip.
- The JSON harness and core unit suite run without network access or launching a host application.

The learning recovery suite covers schema rejection, queue saturation, export/import replacement, and SQLite lock errors:

```text
cargo test -p yivacy-user --features recovery-tests --locked --offline
```

CI runs the portable workspace suite plus the Windows TSF target check.
