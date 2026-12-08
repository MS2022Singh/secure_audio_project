# Diviora native APO

System-wide processing uses Windows' documented audio processing object (APO) interface: Windows loads `DivioraAPO.dll` into `audiodg.exe` on the real speakers. There is no VB-Cable, service, shared memory or extra install.

```
Diviora app (Administrator)            audiodg.exe (Windows audio)
  Upload config  -> held in RAM          DivioraAPO.dll
  Lock Config    -> encrypt (DPAPI) ---> watches %ProgramData%\Diviora\apo\config.dvr
                    + ACL-lock folder    decrypts, parses (Rust diviora-dsp), hot-swaps filters
                                         writes status\apo_status.json every second
  Developer panel status <---------------- (pid, process, frames, config state)
```

## Supported files (only these are built)

| File | Role |
|---|---|
| `src/DivioraAPO.cpp`, `include/DivioraAPO.h` | The APO itself (IAudioProcessingObject, IAudioProcessingObjectConfiguration, IAudioProcessingObjectRT, IAudioSystemEffects2) |
| `src/ConfigManager.cpp`, `include/ConfigManager.h` | Watches, decrypts and hot-reloads the config; writes the status file |
| `src/ClassFactory.cpp` | COM factory, `DllRegisterServer` (CLSID + AudioEngine registration) |
| `include/diviora_dsp.h` | C interface to the Rust parser and filter engine (`../diviora-dsp`) |
| `DivioraAPO.def` | DLL exports |
| `tests/apo_selftest.cpp` | Safe test: drives the DLL as audiodg does, with no system changes |
| `build_native_apo.bat` | The only build script |
| `../windows-installer/install_native_apo.ps1` | Install, verify and uninstall, with backup and automatic rollback |

## Legacy files (removed)

Earlier attempts — the competing APO implementations, the VB-Cable bridge service (which wrote
fake "APO" diagnostics), the mode-slot injector, registry-hack scripts and Python prototypes —
were removed because the app no longer uses them. They remain in git history: commit `86f1002`
is the last commit that contains them.

## Steps on Windows

```bat
windows-apo\build_native_apo.bat
windows-apo\build\Release\apo_selftest.exe
```
The self-test must print `ALL CHECKS PASSED`. Then, in an Administrator PowerShell:
```powershell
powershell -ExecutionPolicy Bypass -File windows-installer\install_native_apo.ps1
# reboot, play YouTube, then:
powershell -ExecutionPolicy Bypass -File windows-installer\install_native_apo.ps1 -Verify
```
Run Diviora as Administrator, upload the config and press **Lock Config**. Changes apply in about one second, with no reboot. To undo everything, run `install_native_apo.ps1 -Uninstall` and then reboot.

## What Windows requires (learned on the target hardware)

- **COM aggregation:** `audiodg.exe` creates the APO with `CreateInstance(outer, IID_IUnknown)`.
  `src/DivioraAPO.cpp` implements an inner non-delegating `IUnknown`; the self-test checks this path.
- **Composite effect lists:** on current DCH drivers (here Realtek + Waves), Windows reads
  `{d04e05a6-…},13` (stream), `,14` (mode) and `,15` (endpoint). The installer prepends Diviora to
  `,13` and keeps the existing entries. Legacy `,5/,6` are used only when no composite list exists.
- **Write-restricted token:** the status folder grants `NT SERVICE\Audiosrv` and `WRITE RESTRICTED`.
- **Reboot or `Restart-Service Audiosrv`** after changing the effect list or the DLL.

## Generated DLLs (sealed configuration)

The developer panel's **Generate DLL** appends `[sealed block][u32 length]["DVREMBD1"]` after the last PE section (format in `../diviora-dsp/src/embedded.rs`). `ConfigManager::LoadEmbedded` reads it from the DLL's own file at start; if present, `config.dvr` is ignored. An altered block means pass-through. Test: `apo_selftest.exe --sealed <dll> <want dB>`.

## Safety rules built in

- A missing, corrupt or undecryptable config means pass-through (normal sound), never silence.
- The audio thread never allocates, locks or touches files. New filters are swapped in lock-free.
- Rust panics are caught at the C interface, so a bug in the parser cannot crash `audiodg.exe`.
- The DLL uses the static runtime, so it has no VC++ redistributable dependency inside `audiodg.exe`.
- Only the backed-up values on the default speakers (the stream-effect list and the enhancements flag) are changed, and they are restored exactly on uninstall or on a failed install.
