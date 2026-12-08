# Diviora Psychoacoustics

A music player and **system-wide audio engine for Windows**. The developer's parametric-EQ
configuration and frequency watermark apply to all audio on the PC (the player, browsers,
streaming apps, games) through Windows' own audio-effect interface, from a single installer that
needs no virtual cable and no Secure Boot changes. Configurations stay encrypted and
locked on users' PCs. The developer publishes updates once, and every activated device
applies them automatically. The app also updates itself.

## Download (test build)

Built automatically from the latest green CI run. Direct links work in any browser or phone:

- **Windows installer:** https://github.com/MS2022Singh/secure_audio_project/releases/download/test-build/Diviora-Setup-windows-x64.exe
- **Android APK:** https://github.com/MS2022Singh/secure_audio_project/releases/download/test-build/Diviora-android-test.apk
- All files and notes: https://github.com/MS2022Singh/secure_audio_project/releases/tag/test-build

Test builds aren't code-signed. Windows SmartScreen may say "Windows protected your PC": click
**More info → Run anyway**. Android asks you to allow installing apps from this source.

| | |
|---|---|
| **Users** | [User Manual](docs/USER_MANUAL.md) · [Acceptance tests (how to check everything)](docs/ACCEPTANCE_TESTS.md) |
| **Developer** | [Developer Guide](docs/DEVELOPER_GUIDE.md) · [Native APO](windows-apo/README.md) · [Licence server](backend/README.md) · [DSP core](diviora-dsp/README.md) |
| **Legal** | [Licence](LICENSE.txt) · [Third-party notices](THIRD_PARTY_NOTICES.md) · [Security](SECURITY.md) |
| **Changes** | [Changelog](CHANGELOG.md) |

## Features

- **System-wide sound on Windows**: a native audio processing object (APO) inside Windows audio, reading standard text configuration files (filters, GraphicEQ, convolution, Copy/Channel routing, If/Eval expressions, Device blocks), live reload without reboot.
- **Player** on Windows and Android: library, playlists, video & URL player, full transport controls; the developer's configuration and watermark are applied on phones too (7.1 configurations folded down to stereo).
- **Frequency watermark** (tone or uploaded clip) with detection, verification and audit reports.
- **Licensing**: one licence = one device, invites, activation server, active-installation overview.
- **Publishing**: the developer uploads a configuration once and publishes it; every activated device receives its own end-to-end encrypted copy automatically.
- **Automatic updates** with rollback to the previous build.
- **Hidden developer panel** (password + recovery key, idle lock), security alerts to the developer, consumer screens that never show processing details.

## How the configuration is protected

| Layer | What it does |
|---|---|
| Encrypted at rest, per device | Locked configurations are encrypted with a key of that device (Windows DPAPI / device key on phones); a copied file does not open elsewhere. |
| End-to-end encrypted delivery | The licence server stores only per-device encrypted copies and cannot read them. |
| Developer signature (Ed25519) | Builds made with the developer's public key play only configurations signed with the developer's offline key: nobody else can configure Diviora, and any change makes it play normal sound. |
| Sealed, PC-bound DLL | The developer can generate an engine DLL with the configuration sealed inside, optionally working on one PC only. |
| No notes leave the panel | Comment lines are removed before a configuration is locked, published or sealed. |
| Monitoring | Debugger detection, tamper checks and licence misuse are reported to the developer. |

The signing private key, configurations and developer data are never stored in this repository. Details: [Developer Guide](docs/DEVELOPER_GUIDE.md).

## Status

| Part | State |
|---|---|
| Native APO in `audiodg.exe` on composite (Realtek/Waves DCH) drivers | Working: verified on hardware, including a locked config changing YouTube audio live |
| Encrypted, ACL-locked configuration with live reload | Working (verified on hardware) |
| Frequency watermark (tone or uploaded clip) + detection | Implemented and tested in CI |
| Developer panel, password + recovery key, analysis, reports, export | Implemented |
| Licence server (one ID = one device, invites, config publishing) | Implemented and tested; deployment by the developer |
| Sync service (automatic configuration updates) | Implemented; to be verified on hardware |
| Single Windows installer + signed auto-update | Implemented; first signed release pending the developer's signing key |
| Android | Music player with the developer's configuration and watermark, licence + config sync, developer tools (APK built and emulator-tested in CI; verified on a phone). Android does not allow processing other apps' audio |
| Developer signing + generated DLLs | Implemented and tested in CI (signature, tamper and per-PC checks) |

## Build

```bat
windows-apo\build_native_apo.bat
npm install
npx tauri build
```

Every push is built and tested on Windows by GitHub Actions (`.github/workflows/windows-ci.yml`).
