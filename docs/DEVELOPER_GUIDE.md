# Diviora: Developer Guide

This guide is for the Diviora developer: building, the developer panel, publishing
configurations, releases and auto-update, and the licence server.

## 1. Architecture

```
Developer PC                         Licence server (backend/)            User PC
────────────                         ─────────────────────────            ───────
Diviora app (developer panel)        FastAPI + SQLite                     Diviora app (consumer)
  upload Equalizer APO config  ──►   POST /admin/config (AES-GCM at rest)   activate licence ──► /activate
  watermark settings                                                      diviora-sync service (SYSTEM)
  Lock Config ─► local config.dvr                                            polls /config every 5 min
              └► publish ───────────────────────────────────────────────►   writes config.dvr (DPAPI + ACL)
                                                                          DivioraAPO.dll in audiodg.exe
GitHub Actions (tag v*) ─► signed installer + latest.json ─► app auto-update   reads config.dvr, EQ + watermark
```

| Folder | What it is |
|---|---|
| `windows-apo/` | Native APO (`DivioraAPO.dll`), self-test, build script. See `windows-apo/README.md`. |
| `diviora-dsp/` | Rust DSP core: Equalizer APO parser, filters, watermark, analysis, CamillaDSP export. Linked into the APO and the app. |
| `diviora-client/` | Shared by app and service: locked-config writer, device ID, server client, sync. |
| `diviora-sync/` | Windows service that applies published configurations. |
| `src-tauri/`, `frontend/` | The desktop app (Tauri v2). |
| `windows-installer/` | APO install/verify/uninstall script and endpoint injector. |
| `backend/` | Licence and configuration server. |

## 2. Building on Windows

Requirements: Visual Studio 2022 (Desktop C++ workload), Rust (stable, MSVC), Node.js.

```bat
windows-apo\build_native_apo.bat
windows-apo\build\Release\apo_selftest.exe
npm install
npx tauri build
```

The self-test must print `ALL CHECKS PASSED`. The installer is written to
`src-tauri\target\release\bundle\nsis\`. To develop with hot reload, run `npx tauri dev`
after `build_native_apo.bat`; the bundle references the built APO files.

Every push also runs **`.github/workflows/windows-ci.yml`** on GitHub's Windows machines:
DSP tests, the MSVC APO build, the self-test (including audiodg-style COM aggregation),
the sync service build, the server tests and the app unit tests.

## 3. Developer panel

Open it with **Ctrl + Shift + D** (on a phone: tap the **DIVIORA** logo 7 times quickly), then sign in with the developer password. Press the shortcut again to close it and lock the developer session. Once unlocked, the developer can also use the player without a consumer licence.

- **Developer password (built into the app):** only the developer's password opens the panel,
  on every device. Users cannot create or reset a developer password on their own device.
  The app contains only a salted PBKDF2-SHA256 hash of it (`src-tauri/developer_access.json`).
  The recovery key also unlocks the panel.
  **To change the password:** unlock the developer panel, go to **Developer Password**, enter the
  current password (or recovery key) and the new one twice, press **Change password**. It works
  immediately on that device and the old password stops working there; do the same on each of your
  devices. A user cannot do this: the change only works with the real current password or recovery
  key (the new password unlocks only by decrypting the built-in secret). Optionally send the file
  contents shown afterwards to build the new password into the app for every device.
- **Server-side protection:** every developer action (upload/lock config, watermark settings,
  reports, invites, status) is refused by the app's core unless the panel was unlocked with the
  password in this session; hiding the buttons is not the protection. Five wrong passwords lock the
  login for 60 s, and the count survives restarting the app.
- **Upload config:** Equalizer APO 1.4.x `.txt`. Select the configuration **together with** any
  files it uses (its `Include:` .txt files and `Convolution:` .wav impulse responses, multi-select
  in the file picker); they are embedded in the locked configuration. Diviora reads it
  exactly like Equalizer APO 1.4 (checked against its source code): Preamp; all its Filter types
  with its default values (notch Q 30, shelf S 0.9, LS/HS corner frequency, BW Oct, slope dB/12);
  IIR; GraphicEQ; Convolution; Channel (L R C LFE RL RR SL SR by layout, numbers, and virtual
  channels); Copy, which creates virtual channels from new names, as Equalizer APO does; Delay;
  Device; Include; Stage; If/ElseIf/Else/EndIf; Eval; backtick expressions. Lines Equalizer APO
  produces nothing for (unknown filter types such as NOF, per-channel `Delay: L=…`) are listed
  as "ignored, as in Equalizer APO 1.4.2"; `Channels=` inside a Filter line is not read (the
  filter uses the current Channel: selection). Only VST and LoudnessCorrection are not
  supported. Diviora's own extensions (NOF as a notch, per-channel Delay, `Channels=`, Copy
  subtraction) apply only if the file contains `DivioraExtensions: on`.
- **Updates without clutter:** Windows installs new versions by itself (start-up and every 6 hours).
  Phones show **Download update**: the app downloads it into its own storage and opens Android's
  installer (tap **Update**); nothing is saved to Downloads and nothing needs uninstalling. The
  first time, Android asks to allow updates from Diviora.
- **No reboots:** installing, updating and uninstalling restart Windows audio instead (sound stops
  for a few seconds). Locking a configuration applies in about one second. If the status line says
  the engine is not loaded, press **Repair Engine**.
- **Check that it works:** play music, press **Verify System Audio**. Diviora records what the
  speakers play and reports whether the engine processed it with the locked configuration and
  whether the watermark is present.
- **Lock Config:** encrypts the config with DPAPI (machine-bound) and locks it so only Windows
  audio and Administrators can read it. The app must run **as Administrator** for this. With
  developer credentials (section 5), the config is also published to all users.
- **Watermark:** Signature ID, carrier frequency, amplitude, optional uploaded clip, time window,
  interval and auto mode (only under music). **Lock Watermark Settings** saves them; they
  travel inside the locked config.
- **Analysis panel:** measured peak gain, latency, init time and CPU for the uploaded config.
- **Install / Repair System-Wide APO:** re-runs the APO installer (administrator prompt).
- **Free Access Token Generator:** creates single-use invite tokens on the licence server.
- **Reports:** system report (configuration fingerprint only, never the configuration itself),
  watermark report (detects the signature in the loaded file).

## 4. System-wide APO on a development PC

```powershell
powershell -ExecutionPolicy Bypass -File windows-installer\install_native_apo.ps1             # install
powershell -ExecutionPolicy Bypass -File windows-installer\install_native_apo.ps1 -Diagnose   # read-only check
powershell -ExecutionPolicy Bypass -File windows-installer\install_native_apo.ps1 -TestConfig "Preamp: -24 dB"
powershell -ExecutionPolicy Bypass -File windows-installer\install_native_apo.ps1 -ClearConfig
powershell -ExecutionPolicy Bypass -File windows-installer\install_native_apo.ps1 -Uninstall
```

Live logs from inside `audiodg.exe`: Sysinternals **DebugView** as Administrator, with
*Capture Global Win32* on, filtered on `[Diviora]`.

## 5. Licence server

See `backend/README.md` to deploy it. On the developer PC, create
`%LOCALAPPDATA%\Diviora\developer.json`:

```json
{ "server_url": "https://licences.example.com", "admin_token": "<DIVIORA_ADMIN_TOKEN>" }
```

This file lets the developer panel create invites and publish configurations. **Never put it on
a user's PC.** User builds find the server through the `DIVIORA_SERVER_URL` value baked in at
build time (a GitHub secret in the release workflow).

Create licence keys (`curl`, or any HTTP client):

```bash
curl -X POST https://licences.example.com/api/v3/admin/licenses -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" -d '{"days":365,"note":"customer name"}'
```

Revoke a key or release its device binding:

```bash
curl -X POST https://licences.example.com/api/v3/admin/licenses/DVL-XXXX/revoke -H "Authorization: Bearer $TOKEN"
```
```bash
curl -X POST https://licences.example.com/api/v3/admin/licenses/DVL-XXXX/reset-device -H "Authorization: Bearer $TOKEN"
```

## 6. Releases and automatic updates

One-time setup:

1. Generate the update signing key on your PC (keep the private key secret and backed up):
   ```bash
   npx tauri signer generate -w %USERPROFILE%\.tauri\diviora.key
   ```
2. In GitHub, **Settings → Secrets and variables → Actions**, add these secrets:
   - `TAURI_SIGNING_PRIVATE_KEY`: contents of `diviora.key`
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: its password
   - `TAURI_UPDATER_PUBKEY`: contents of `diviora.key.pub`
   - `DIVIORA_SERVER_URL`: your licence server URL

Each release:

1. Raise `version` in `src-tauri/tauri.conf.json` (for example `0.2.0` → `0.3.0`) and commit.
2. Push a tag:
   ```bash
   git tag v0.3.0
   ```
   ```bash
   git push origin v0.3.0
   ```
3. **`.github/workflows/release.yml`** builds and signs the installer and publishes a GitHub
   Release with `latest.json`. Every installed copy updates itself at its next start.

Configuration updates don't need a release: **Lock Config** on the developer PC publishes them,
and users receive them within about 5 minutes.

## 7. Costs (testing is free)

| Item | Needed for | Cost | Free alternative |
|---|---|---|---|
| Builds, test downloads (GitHub Actions + Releases) | everything | Free (public repository) | – |
| Licence server hosting | users activating over the internet | Small VPS, roughly US$4–6 per month; a domain is optional (about US$10 per year); HTTPS certificates are free (Let's Encrypt) | Run `backend/server.py` on your own PC for testing; Oracle Cloud "Always Free" VM |
| Update signing key (`npx tauri signer generate`) | automatic app updates | **Free**: you generate it yourself | – |
| Windows code-signing certificate | removing the "Unknown publisher" SmartScreen warning | Microsoft Trusted Signing about US$10 per month (check eligibility for your country); OV/EV certificates from CAs roughly US$200–600 per year | None that is legitimate. Users can click **More info → Run anyway**; that is fine for testing |
| Android release signing key | publishing APKs | Free (self-generated) | Debug-signed test APK |
| Google Play developer account | Play Store listing | US$25 one-time | Install the APK directly (sideloading) |

Prices are approximate. Check the providers' current pricing before buying.

## 8. Security notes

### Security alerts and consumer privacy

- **Alerts to the developer.** These are recorded on the device and, if a licence server is set, also on the server:
  - several wrong developer passwords (lockout);
  - a debugger attached to Diviora;
  - a locked configuration altered or copied from another device;
  - a licence tried on a second device;
  - an unknown licence key;
  - a reused invite token;
  - a wrong developer token sent to the server.

  They appear in **Developer panel → 05 Security → Security Alerts**. A red banner at the top of the developer panel shows new alerts.
- **Consumers see no processing details.** The player shows only a small green dot on the cover while the Diviora sound is active. The mode ("system-wide engine", "in-app processing"), the configuration and the watermark are shown only after the developer password.
- **Download Processed Audio** is developer-only, in the interface and in the backend. The video player hides the browser's own download option.
- **The developer session locks itself** after 15 minutes without input. The page drops its copy of an uploaded configuration as soon as the backend has it.
- **Phones:**
  - Lock Config stores the configuration encrypted with the phone's own key, in the app's private storage, so the player keeps applying it after a restart.
  - Configurations received from the licence server are stored the same way.
  - A file that fails to decrypt is deleted and reported as an alert.
  - Windows-only tools (Verify, Diagnosis, Repair, Compare, the engine status line) are hidden on phones.
  - The phone has no Windows speaker name, so the player applies everything not device-specific plus the configuration's first `Device:` block.
- **Watermark clip mode** is detected with a matched filter against the exact keyed clip sequence, in Verify, in the audit report and in file checks. The audit report checks the track selected in the player.


- No default passwords. The developer password and recovery key are built in only as salted
  PBKDF2-SHA256 hashes (600 000 rounds); change the password before the first public release.
- `config.dvr` is DPAPI-encrypted per machine and ACL-locked. An administrator on a user's PC can
  still read Windows audio's memory; DPAPI and ACLs stop normal users and stop copying a config to
  another PC.
- The update signing key and `DIVIORA_ADMIN_TOKEN` are the two critical secrets. Store them offline.
- This repository is **public**. Make it private if the source code should not be visible.

### Phone processing, diagnosis, installations, media exports

- **Phone player.** The phone has no Windows device name, so on first play of a configuration it measures test noise and picks:
  - the `Device:` section that changes the sound most;
  - the layout: stereo, or 7.1 as on a PC with surround speakers, folded down to stereo (centre and surrounds at −3 dB, LFE at −6 dB).

  The watermark is added after the fold-down, so its level is as set. The choice is cached per configuration.
- **Verify and Audio Diagnosis on phones.** They report, without values:
  - where the configuration comes from;
  - which section and layout the phone uses;
  - an end-to-end test: test sound through the real player, with level and tone change per channel, plus watermark detection.

  Repair is Windows-only, since phones have no system engine.
- **Explain Configuration** runs entirely on the device. Nothing is sent anywhere.
- **Active Installations (04 Users).**
  - Every installation's licence, status, app version and platform, last contact and configuration version, refreshed automatically.
  - Totals: active, online in the last 24 h, seen in the last 7 days, not activated, expiring within 14 days, expired, revoked, old configuration, unused invites, alerts in the last 7 days.
  - Apps identify themselves to the licence server only as `Diviora/<version> (<os>)`.
- **Security Alerts** are graded high, medium and low, with a 30-day summary.
- **Developer exports in the Video & URL player.**
  - **Download processed audio:** WAV, for a file you open or a direct https media link. MP4, M4A and MOV with AAC sound are supported.
  - **Download processed video:** WebM, recorded in real time with the processed sound.
  - YouTube links cannot be exported: YouTube does not allow downloading, and its player gives no access to the sound.

## Generate DLL (developer only)

**Developer panel → ⚙ Generate DLL** saves `DivioraAPO-config-<date>.dll` (Desktop on Windows, `Download/Diviora` on phones).

- It is the normal engine `DivioraAPO.dll` with the current configuration (equalizer, include and impulse files, watermark) sealed at the end of the file: AES-256-GCM encrypted, so the text is never readable in the file, and any changed byte is rejected (the DLL then plays normal sound, never an altered configuration or silence).
- Windows loads it exactly like the normal engine. A generated DLL uses only its own sealed configuration and ignores `config.dvr`; the status file reports `"embedded_config": true`.
- To use it: replace `C:\Program Files\Diviora\DivioraAPO.dll` with it (renamed to `DivioraAPO.dll`) and restart Windows audio (or reboot).
- On a phone the engine is fetched from the current test build (nothing is sent); on Windows the installed copy is used.
- Limit: the key is built into the code. Ordinary tools cannot read or change the configuration, but an expert reverse engineering the DLL could recover it; no software that must run a configuration can prevent that.
- Checked on every build: CI seals `Preamp: -9 dB` into a copy, and `apo_selftest.exe --sealed` confirms -9 dB with a conflicting config.dvr present, and 0 dB (pass-through) for a copy with one altered byte.

## Developer signing key (only the developer can configure Diviora)

**Developer panel → Security → ✍️ Developer Signing Key.**

1. Type a backup passphrase (12+ characters) and press **Create signing key** (once, on your main PC). It shows your **public key** and saves `Diviora-signing-key-BACKUP.dvrkey` (encrypted with the passphrase).
2. Copy the backup file to two offline USB drives, then delete it from the Desktop/Downloads. Keep the passphrase separately. Without both, a lost key cannot be recovered.
3. On GitHub: **Settings → Secrets and variables → Actions → Variables → New repository variable**: name `DIVIORA_SIGNING_PUBKEY`, value = the public key (64 characters). It is not a secret. From the next build, the Windows engine and the apps play **only** configurations signed with your key; everything else plays normal sound. CI checks this on every build.
4. On another developer device (for example your phone): **Import backup** with the same passphrase.

From then on Lock Config, Publish and Generate DLL sign automatically, and comment lines are removed first. Audio Diagnosis shows the signature state. Changing the key later means a new build with the new public key; configurations signed with the old key then stop playing.

Generate DLL asks which PC the DLL is for: its Device ID (from that PC's Licence screen), empty for this PC (Windows), or `any`. A DLL for one PC plays normal sound on every other PC.


## Converter

Developer panel → section 01 → **Converter**. Add files and/or paste direct https:// media links (one per line), choose *Processed audio (WAV)* or *Processed video (WebM, recorded in real time) + audio*, press **Convert**. Each output carries your configuration's sound and the watermark; the configuration itself stays encrypted in Diviora and is never written into the files. If the configuration's boost would be cut off at full scale, the export is processed with 6 dB of headroom (the summary says so). For streaming sites such as YouTube use the screen recorder.

Formats: MP3 (320 kbps, the watermark is verified in the file), WAV, MP4 + MP3, WebM + WAV. MP4 needs a WebView that can record MP4 (current Edge WebView2 on Windows, recent Android System WebView); otherwise the video is saved as WebM and the result says so.

**Queue and quality.** *Add files* and *Add folder* add to the queue (a folder adds every audio / video file in it); links can be direct media links or YouTube links (YouTube gives the processed sound as MP3 / WAV; for its picture use the Screen recorder). *Clear queue* empties it. Next to the output type type any bit rate (MP3, kbps) or bit depth (WAV: 8, 16, 24, 32, or 32f / 64f for float) and any sample rate in Hz (empty = as the source). MP3 has fixed sample rates (up to 48 kHz) and bit rates (up to 320 kbps): the nearest is used and the result says so. The configuration is applied at the chosen rate.

**Phone: YouTube through Diviora.** In the phone's Video & URL player a YouTube link now plays with your configuration and watermark: Diviora loads the video's sound and plays it in step with the muted picture. It works only for what plays inside Diviora, not for other apps.

## Screen recorder (PC)

Developer panel → Converter → **Screen recorder**. Press *Start recording*, choose a screen, window or tab in the Windows picker and tick *Share system audio*. *Stop and save* writes an MP4 (or WebM) to the Desktop, plus an MP3 of the sound if ticked. The video is written to disk while recording. When the Diviora engine runs on the speakers, the recorded sound already has your configuration and watermark and is not processed again. On phones, use the phone's own screen recorder (sound: Media) and add the recording to the Converter.

## Download folder

Converter → **Save to … / Change folder** picks the folder for everything the developer panel saves (converted files, recordings, reports, generated DLLs). It is remembered; the default is the Desktop. On phones files go to Download/Diviora and the app's library.

## Approved developer devices

Developer panel → Security → **Approved developer devices**.

1. On the device that has your **signing key**: enter the number of devices allowed, press *Add this device*, and add the other devices' IDs (each device's login screen shows "This device: DIVIORA-HWID-…"), one per line with a label. Press *Sign, save and export the list*: it is saved as `developer_devices.txt` in your download folder.
2. On each other device: login screen → **Import device pass** → choose that file, then log in.
3. To switch the limit on in the app, the file must be in the build as `src-tauri/developer_devices.txt` (with your public key set as `DIVIORA_SIGNING_PUBKEY`). From then on, a device not on the list is refused before the password is checked, and you get the alert "Developer login tried on an unapproved device".

To remove a device: save a new list without it and build it into the next version (a newer list replaces older ones everywhere). On Android, the Device ID changes if the app is uninstalled or its data cleared: add the new ID.

## Public downloads repository (updates while the source is private)

The source repository is private, so installed apps cannot read its releases. Every build is also published to the public repository **MS2022Singh/diviora-downloads**, which holds only the installers, the engine DLL, checksums and the update file (`latest.json`): no source code and no configuration. All app versions from 0.3.89 on look for updates there.

One-time setup by the developer:
1. Create the public repository `diviora-downloads` on GitHub (tick "Add a README file" so it is not empty).
2. Create a fine-grained personal access token: GitHub → Settings → Developer settings → Fine-grained tokens → Generate new token. Repository access: *Only select repositories* → `diviora-downloads`. Permissions → Repository → **Contents: Read and write**. Set an expiry and renew it before it ends.
3. In this (private) repository: Settings → Secrets and variables → Actions → New repository secret, name `DIVIORA_DOWNLOADS_TOKEN`, value: the token.
4. Re-run the latest build (or push a change). Then install that version by hand once on each device (older versions still look in the private repository); from then on updates arrive automatically.

## Links from other sites, inspector and resolver

- The video player's link box takes page links of YouTube and other sites. Readers (src-tauri/src/links.rs): Vimeo, Dailymotion, SoundCloud, X, Reddit, Streamable, archive.org, public Instagram posts, and a general page reader (meta tags, video/audio tags, player data). HLS (.m3u8) streams are joined into one sound file (TS → AAC/MP3, fMP4, packed audio, AES-128).
- The sound is loaded into the app's storage and played by the Diviora player (configuration + watermark); the picture plays muted and kept in step, or the sound plays alone where the picture cannot be shown.
- PC fallback: yt-dlp (src-tauri/src/ytdlp.rs), downloaded from its official release and checked against SHA2-256SUMS, refreshed weekly.
- Not possible: DRM services, live streams, posts needing a login.
- Inspector: developer panel → Security → Link & service inspector (command `link_inspect`, developer only). The YouTube method that worked is remembered (link_memory.json in the client folder) and tried first.
- CI step "Live check of the link readers" runs `cargo test --lib live_sites -- --ignored --nocapture` (report only).
