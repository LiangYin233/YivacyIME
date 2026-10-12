---
name: windows-tsf-registration
description: Register or activate Yivacy's Windows TSF profile, refresh the development DLL, and troubleshoot profile or host loading problems.
---

# Windows TSF Registration

Use this skill when changing the TSF DLL, profile, registration categories, or registration icon, and when diagnosing TSF activation on Windows.

## Development registration

- From the repository root, use `tools/dev/bridge.ps1` to build the debug TSF crate and stage `artifacts/yivacy_tsf.dll`. For development registration, the registered path must be the absolute path to this staged DLL, never a path under `target/`.
- Run `.\tools\dev\bridge.ps1 -Register -Activate` from an elevated PowerShell to build, stage, register, and activate. The helper enforces elevation when `-Register` is used. Run `.\tools\dev\bridge.ps1` without switches to build and stage only.
- The helper stops `ctfmon.exe` to release its DLL mapping. It does not stop other host applications or the server and candidate window. Close TSF host applications that still hold the DLL before retrying; if staging fails, the helper lists DLL holders. `-AlsoClose` force-stops the named processes, so use it only for disposable test hosts.
- Restart host applications after staging, or sign out and back in, so they load the new DLL. `ctfmon.exe` restarts on demand.
- The bridge helper updates the staged DLL but does not refresh `artifacts/manifest.json`; if present, that manifest still describes the previous package. After TSF-only development work, run `cargo xtask package` before finalizing and confirm the expected files and manifest are current.
- Registration reads `assets/logo.ico` beside the registered DLL when present. Keep the source icon in canonical `assets/` and use the full package build to refresh the staged `artifacts/assets/` files after icon changes.

The current registration code uses `ITfInputProcessorProfileMgr` for the simplified Chinese Yivacy Pinyin profile and `ITfCategoryMgr` for its TSF categories. Registration writes the Yivacy-owned COM entry under the current user's registry hive. Keep registration and unregistration limited to Yivacy-owned profile, category, and COM entries; TSF unregistration does not delete dictionary or learning data.

## Packaged registration

`cargo xtask package` stages the complete runtime in `artifacts/`, including `install.ps1` and `uninstall.ps1`.

- Running `artifacts/install.ps1` requests elevation, registers the DLL from `artifacts/`, and activates the profile.
- `artifacts/install.ps1 -Install` copies the runtime to `%LOCALAPPDATA%\YivacyIME\bin` and registers that installed DLL. Its registration path is therefore different from the development `artifacts/` path.
- `artifacts/install.ps1 -Unregister` removes the TSF registration and exits; it does not remove the installed runtime.
- Use `artifacts/uninstall.ps1` to remove the `%LOCALAPPDATA%\YivacyIME\bin` runtime. User data is preserved by default; `-PurgeData` also deletes it.

## Runtime and smoke checks

- On TSF activation, the bridge starts the adjacent `yivacy-server.exe` when the engine pipe is unavailable and the executable exists. It starts `yivacy-ui.exe` when the UI pipe is unavailable, the executable exists, and no UI process is already detected. In the development loop, `.\tools\dev\server.ps1` rebuilds, stages, and restarts the server; `.\tools\dev\ui.ps1 -Build` builds, stages, and restarts the candidate window. Neither helper changes TSF registration.
- Run `.\tools\dev\status.ps1` to inspect staged files, the registered DLL path, running processes, and named-pipe endpoints.
- For an end-to-end check, ensure the profile is registered and the bridge, server, and candidate window are available, then run `.\tools\dev\windows-tsf-smoke.ps1`. It opens a WinForms host and reports activation, candidate visibility, preedit length, commit result, and whether the DLL loaded. By default it writes `build/windows-tsf-smoke.json` and the adjacent `.tsf.log`.

## Troubleshooting

If selecting Yivacy falls back to Microsoft Pinyin or the host does not load the service:

1. Check `status.ps1` and confirm the registered DLL path points to the intended staged or installed runtime, as appropriate.
2. Confirm the DLL architecture matches the host process, the file exists, and the host has been restarted since it was staged.
3. Check the registration and activation HRESULTs. When using the development helper, registration must run elevated; the packaged installer requests elevation itself.
4. Confirm the simplified Chinese profile and expected Yivacy profile GUID are registered and active. After a successful COM activation, investigate the server/UI named pipes and logs.
5. The runtime log is `logs/tsf-runtime.log` under `YIVACY_DATA_DIR`, or under `%LOCALAPPDATA%\YivacyIME\logs` when that variable is unset. Server and UI logs are written beside it when the TSF runtime starts those processes.

Record the Windows build, host architecture, registered DLL path, HRESULTs, and profile state. Do not record preedit text, candidate text, or document contents.
