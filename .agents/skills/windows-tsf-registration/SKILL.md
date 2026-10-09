---
name: windows-tsf-registration
description: Register, activate, and troubleshoot the Yivacy Windows TSF DLL and profile on a development machine.
---

# Windows TSF Registration

Use this skill whenever the Windows TSF DLL, language profile, COM registration, or input-source activation is changed.

## Registration invariants

- Build the target architecture first. Register the exact absolute path of `yivacy_tsf.dll`; do not register a CLI executable, a stale copy, or a relative path.
- Run registration and unregistration from an elevated PowerShell. Windows may return the unhelpful `0x80004005 (E_FAIL)` from TSF profile/category APIs when the caller lacks the required registry or TSF permission.
- The registration implementation uses `ITfInputProcessorProfileMgr::RegisterProfile` and `UnregisterProfile`, plus `ITfCategoryMgr::RegisterCategory`. Keep this flow aligned with Microsoft's TSF samples and Weasel's `Register.cpp`; do not revert to the legacy `ITfInputProcessorProfiles::Register` flow without verifying the target Windows build.
- Keep the registered DLL at the same stable path while the profile is enabled. Side-by-side builds must use a new explicit path and a deliberate unregister/register cycle.
- Unregistration must remove only Yivacy-owned COM/TIP/profile/category entries. It must not remove dictionaries, learning data, or unrelated input methods.

## Development commands

```powershell
cargo build --target x86_64-pc-windows-msvc -p yivacy-tsf --locked --offline
$dll = (Resolve-Path .\target\x86_64-pc-windows-msvc\debug\yivacy_tsf.dll).Path
cargo run --package yivacy-cli -- tsf unregister
cargo run --package yivacy-cli -- tsf register $dll
```

Start the Tauri candidate process separately. It is not responsible for registering or activating the TSF profile.

## Activation fallback diagnosis

If selecting Yivacy immediately returns to Microsoft Pinyin, treat it as TSF activation failure first. Check, in order:

1. The registered `InprocServer32` value points to the current absolute DLL and the DLL architecture matches the host.
2. `DllGetClassObject` and `DllCanUnloadNow` are exported and the DLL can be loaded with `LoadLibrary`.
3. `ITfTextInputProcessor::Activate` completes without an HRESULT error. Log failures from `AdviseKeyEventSink`, COM marshaling, transport startup, and session initialization.
4. The active profile has the expected language id, profile GUID, and keyboard category. Remove stale Yivacy-owned TIP entries before retrying registration.
5. Only after activation succeeds, debug candidate-pipe or Tauri rendering behavior.

Record the Windows build, architecture, absolute DLL path, registration HRESULT, activation HRESULT, and whether the profile remains selected. Do not log preedit text, candidate text, or document contents.

## References

- Microsoft: `ITfInputProcessorProfileMgr::RegisterProfile` https://learn.microsoft.com/en-us/windows/win32/api/msctf/nf-msctf-itfinputprocessorprofilemgr-registerprofile
- Microsoft TSF samples: `Samples/Win7Samples/winui/input/tsf/textservice/*/Register.cpp`
- Weasel TSF registration: `WeaselTSF/Register.cpp` in https://github.com/rime/weasel
