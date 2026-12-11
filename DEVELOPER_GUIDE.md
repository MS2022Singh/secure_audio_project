
## Compare with Equalizer APO 1.4.2 (ground truth)

Checks Diviora against the real Equalizer APO with your own configuration, on your own PC.

1. Upload the configuration in the developer panel.
2. Press **Compare with Eq. APO** (More tools). The first press creates a folder
   `Diviora_EqualizerAPO_Compare` appears on the Desktop, holding `test_input.wav` (6 s of noise) and `run_with_equalizer_apo.bat`.
3. On a PC with Equalizer APO 1.4.2:
   1. Load the same configuration in its Configuration Editor and save it.
   2. Double-click the .bat. It runs Equalizer APO's own `Benchmark.exe -i test_input.wav -o eqapo_output.wav -v`, and also keeps Equalizer APO's log.
4. Press **Compare with Eq. APO** again. You get:
   - the level and the gain in 20 bands for each channel, Equalizer APO next to Diviora;
   - the waveform difference;
   - the L/R mixing;
   - Equalizer APO's own messages about invalid or ignored lines.

   All numbers are hidden in the messages as `#`.

The comparison only reads those files. Nothing is uploaded.

## Network use (security)

| Connection | When it happens |
|---|---|
| The update manifest (GitHub release) | Only the version check. Nothing is sent. |
| Your licence server | Activation, licence check and configuration download, using HTTPS only (plain HTTP is allowed only to this computer, for testing). |
| Your licence server | **Security alerts** (metadata only): the kind of event, a fixed description, the time and a hashed device code. Never configuration data, passwords, tokens or file contents. |
| Your licence server | Publishing to users happens only when the developer presses **Publish current configuration**. **Lock Config never publishes.** |

The GitHub project sync was removed.

The web view runs under a strict Content-Security-Policy (`connect-src ipc:`), so the user interface cannot send anything anywhere itself. Reports (Explain, Compare, Audio Diagnosis) are only saved on the Desktop.

The Video & URL player loads only the link the user pastes: YouTube links play in YouTube's privacy-enhanced embed (`youtube-nocookie.com`, the only page allowed in a frame), other `https:` links as plain media. Neither can reach the app's commands. On Windows their sound passes through the Diviora engine (configuration + watermark) like all other sound.

## Security alerts and consumer privacy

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

## Publish to users (end-to-end encrypted, one licence = one device)

The developer panel has a card for this: **📡 Publish to Users**.

1. Enter your licence server address (`https://…`) and the developer token, then press **Save server**.
   - The token is stored encrypted for your Windows user (DPAPI).
2. Press **Publish current configuration**. This is how the configuration travels:

| Step | What happens |
|---|---|
| Device key | Every activated device has its own key pair, created on the device. The private key never leaves it (DPAPI, machine scope). Its public key is registered with the licence at activation, and a licence binds to one device. |
| Encryption | Diviora encrypts the configuration with a new random key (AES-256-GCM). |
| Per-device copy | That key is wrapped separately for each activated device's public key (X25519 + HKDF-SHA256). |
| Server | The server receives only ciphertext. It cannot read the configuration, and it refuses plain text. |
| Device | The device unwraps its copy, decrypts the configuration and locks it for the APO. Another device cannot open it. |

Devices activated after a publish get access automatically the next time the developer panel is open. You don't need to publish again.

**Withdraw from users** stops the distribution.

## Updates and rollback

Every push builds and publishes two pre-releases on GitHub:

| Release | Contents |
|---|---|
| `test-build` | The newest build. Apps update to it automatically. |
| `previous-build` | The build before it, for rollback. Only one is kept, so older builds don't pile up. Its release notes link that version's source code. |

**Licence → ↩ Roll back to previous version** (Windows):
1. Installs the previous build, after checking its signature.
2. Holds the version you left, so it is not installed again automatically.
3. Resumes automatic updates with the next newer build.

Android does not allow installing an older version over a newer one. To roll back on a phone, uninstall Diviora, then install the APK from `previous-build`.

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
