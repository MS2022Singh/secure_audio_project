# Changelog

## Unreleased — YouTube: add the TV-embedded client

- Phone YouTube: added the TV-embedded player as another client to try when the app clients are turned away with "Sign in to confirm you're not a bot". It uses a different request path that sometimes still returns a direct, un-gated sound stream. The resolver tries it in turn and remembers whichever works.

## Unreleased — configuration format hidden in the engine; MP3 off by default

- The configuration language's keywords no longer appear as plain text in the engine (DivioraAPO.dll) or the app. The parser now compares a case-folded hash of each command, filter type, watermark field and expression function/variable against stored numbers, and the few developer-facing messages that named the format are stored XOR-encoded and decoded only in memory. A `strings` scan of the engine reveals none of: Preamp, Filter, Channel, Device, Copy, Delay, Include, GraphicEQ, Convolution, LoudnessCorrection, DivioraWatermark/Clip, DivioraExtensions, DivioraFile, If/ElseIf/Else/EndIf/Eval, the filter types (PK, LS, HS, LP, HP, NOF…), the watermark fields (Id, Freq, Amp…), the expression variables (sampleRate, channelCount, deviceName…) or functions. The developer's own configuration and its values were already encrypted; this hides the format's vocabulary too. Reading and writing configurations is unchanged.
- CI now fails the build if any of these keywords becomes readable in DivioraAPO.dll again.
- Screen recorder: "also save MP3 of the sound" is now unchecked by default (the developer chooses each time).

## Unreleased — installer shows no engine details

- The installer's "Show details" listed the engine self-test (sample settings used to test the engine, registry entries and the engine's status). It now shows only the step names: the install script's output is no longer passed to the installer (nsExec::Exec), the self-test prints only pass/fail (details with --verbose for the developer), helper output is discarded, and Verify / Diagnose no longer print the engine status file. install.log keeps only the last run and is readable by administrators only.

## Unreleased — links from other sites, inspector, resolver

- Links from YouTube and other sites play through Diviora on phones and PCs (configuration + watermark): new link readers for Vimeo, Dailymotion, SoundCloud, X (Twitter), Reddit, Streamable, archive.org, public Instagram posts, and any page that names its video or audio. HLS streams (.m3u8: transport stream, fragmented MP4, raw AAC/MP3 parts, AES-128 encryption) are joined into one sound file; seeking works in all of them. The picture plays muted where the device can show it, otherwise the sound plays alone.
- PC: yt-dlp (public domain) as second reader for sites the built-in readers do not know; downloaded from its official release when first needed, checked against the published SHA-256 list, refreshed weekly.
- Developer inspector (Security → Link & service inspector): checks each YouTube method, the site readers, the Instagram player, the update channel, yt-dlp, the signing key and the device list; tests any pasted link end to end. No configuration data is read or sent.
- Automatic resolver: the YouTube method that worked is remembered and tried first next time.
- Developer exports and the converter accept the same links.
- Every build runs a live check of the readers (report in the build log).

## Unreleased — YouTube sound refusals, Instagram embeds

- Phone YouTube sound: a visitor ID is fetched first (YouTube ties stream links to it); each piece is tried with the range parameter and then with a Range header; if YouTube refuses a piece, the stream is asked for again with the next client and loading continues from the same point. The developer sees which client was refused at which point.
- Instagram embeds were blocked by the app's content security policy (net::ERR_BLOCKED_BY_CSP): instagram.com is now allowed as a frame source.

## Unreleased — phone YouTube more reliable

- Phone YouTube links: the picture now plays in YouTube's own embedded player (muted) and the sound through Diviora, kept in step through the player's state messages (play, pause, seek, buffering; drift corrected). Before, the phone's WebView could be refused YouTube's direct picture stream and fell back to unprocessed sound.
- The sound stream is fetched with the matching client identity, tested before use, with a second client as fallback.
- The reason for a fallback is shown to the developer (it was overwritten before); consumers see no processing status.

## Unreleased — developer manual, watermark section moved

- Developer manual (docs/Diviora-Developer-Manual.pdf, source docs/developer-manual.html): every developer feature, first-time security setup, passwords, signing key, approved devices, updates and troubleshooting.
- Developer panel: Watermark is now section 02, above Device & analysis (03).
- The private repository's own release points at its own files, so apps older than 0.3.89 can still install it while that repository is public.

## Unreleased — updates from a public downloads repository

- The source repository is private, so apps now look for updates in the public repository MS2022Singh/diviora-downloads (installers, engine DLL, checksums and update file only). Every build is published there (secret DIVIORA_DOWNLOADS_TOKEN) as well as in the private repository. Rollback works the same way.

## Unreleased — approved developer devices, free converter settings

- Approved developer devices: the developer sets how many devices may open the developer panel and lists them (by Device ID, shown on each device's login screen). The list is signed with the developer signing key, so it cannot be edited to add a device. Other devices are refused before the password is checked, and the developer gets an alert. New devices get the list as a "device pass" file (login screen → Import device pass); the list built into the app (src-tauri/developer_devices.txt) switches the limit on and, when a newer list is built in, removes devices everywhere. The list holds only one-way codes of Device IDs and labels.
- Converter: bit rate / bit depth and sample rate are typed freely. WAV: any sample rate, 8 / 16 / 24 / 32-bit or 32 / 64-bit float. MP3: the format has fixed rates and bit rates, so the nearest is used and the result says so.

## Unreleased — YouTube through Diviora on phones, converter queue and quality

- Phone player: YouTube links play through the Diviora player (configuration + watermark). The app reads the video's streams from YouTube's own player service (own code, no GPL), loads the sound (AAC) and plays the picture muted in step with it. If YouTube refuses, the link falls back to YouTube's embedded player (sound not processed) and says so. Only inside Diviora: not device-wide.
- Converter: add whole folders, files are added to a queue (Clear queue empties it) and converted one after another; YouTube links give processed MP3 / WAV; choose MP3 bit rate (96–320 kbps), WAV bit depth (16 / 24-bit, 32-bit float) and the output sample rate (44.1–192 kHz; MP3 up to 48 kHz). The configuration is applied at the output rate.

## Unreleased — clip watermark mixed whole

- A predesigned watermark clip is now mixed in whole and unchanged (peak at the Amplitude), once at the start of every interval (interval 0 = looped continuously), so a spectral picture in it shows in a spectrogram as designed. Before, it was chopped by the tone's on/off code. Detection follows the same mixing.

## Unreleased — phone video sound processed, peak limiter, watermark checks

- Phone Video & URL player: video files and direct media links now play their sound through the Diviora player (configuration + watermark) while the picture plays muted, kept in step (seek, pause, buffering). MP4 / M4A / MOV sound (AAC) is decoded by a streaming decoder, so the audio player also plays M4A.
- Instagram links (reel / post / tv) play in Instagram's embedded player, like YouTube. Embedded players cannot be processed on a phone; on a PC the Diviora engine in Windows audio processes them.
- Peak limiter instead of 6 dB headroom: the phone player and exported files keep the configuration's full boost; only peaks that would go over full scale are turned down smoothly (no cut-off, no distortion). Unprocessed playback is no longer 6 dB quieter.
- Every export reports whether the watermark is in the file (WAV and MP3); Converter → "Check a file for the watermark" checks any file. Recorded video sound uses 320 kbps.

## Unreleased — download folder

- Developer downloads (converter, recordings, reports, DLLs) go to a folder the developer chooses (Converter → Change folder; remembered). Default: Desktop.

## Unreleased — MP3 / MP4 and a screen recorder

- Converter: processed audio as MP3 (320 kbps; the watermark is checked in the MP3 and the result reported) or WAV; processed video as MP4 (where the WebView can record MP4, else WebM) plus MP3, or WebM plus WAV. MP3 encoding is pure Rust (rusty_mp3, Apache-2.0): no GPL/LGPL code added.
- Screen recorder (PC, developer panel): records a screen, window or tab with system sound, written to disk while recording, plus an MP3 of the sound. On a PC whose speakers run the Diviora engine the sound already carries the configuration and watermark, so it is not processed twice. Phones: use the phone's screen recorder and then the Converter.
- Video exports in the media player also prefer MP4.

## Unreleased — phone headroom, restored lock state, converter

- Phone player: plays 6 dB below full scale (with or without a configuration), so a configuration's boost is heard as on the PC instead of being cut off at full scale by the safety limit. The diagnosis says so.
- After a restart the developer panel shows the locked configuration again (name, ENABLED/DISABLED) and the equalizer switch works without uploading again: an encrypted copy (this device's key, comment lines removed) is kept after Lock Config and deleted by Remove. Nothing is sent anywhere.
- Converter (developer panel): several files and direct https:// links at once → processed audio (WAV) or processed video (WebM) with the configuration and watermark. The configuration is never written into the output. Exports get 6 dB headroom automatically when the boost would otherwise be cut off.

## Unreleased — changes heard during playback; playing on while minimised

- The app's player (phone and PC) now follows configuration changes while a track plays (equalizer on/off, Lock Config, a new upload, the watermark, or the Windows engine taking over) within about half a second, instead of only from the next track.
- PC: switching the equalizer on or off now confirms whether the Diviora engine in Windows audio picked up the change (or says why not, e.g. a generated DLL with a built-in configuration is installed).
- Android: music, videos and links keep playing when the app is minimised or the screen is off; a "Playing" notification is shown meanwhile.

## Unreleased — locked configuration survives restarts and equalizer off/on

- After an app restart (nothing uploaded yet), changing a setting no longer replaces the locked configuration in Windows audio (or on the phone) with an empty or watermark-only one.
- Switching the equalizer off and on again restores the locked configuration system-wide instead of asking for Lock Config.

## Unreleased — sound fingerprint instead of structure

- Configuration confidentiality is a hard rule (SECURITY.md). Audio Diagnosis no longer lists the configuration's stages; it shows a one-way sound fingerprint, on the phone and on the PC, plus a coarse summary (loudness, tone change, mixing). Equal codes mean the phone processes sound exactly as the PC.
- Phone diagnosis also tests a centre sound (the same in both channels, like voice).

## Unreleased — diagnosis names what is missing on the phone

- Audio Diagnosis lists Include files and Convolution .wav files that were not uploaded with the configuration (their settings are then missing), other lines that are not applied (by kind, no values), and whether the stages depend on the music's sample rate.

## Unreleased — proofs of existence, wording

- Every build: SHA-256 of the engine DLL, installer and APK (`SHA256SUMS.txt`), stamped in the Bitcoin blockchain with OpenTimestamps (only hashes are sent). Kept permanently, with that build's engine DLL, in the `proofs` release.
- Public descriptions no longer name another product; they describe the standard configuration text format and Windows' own audio-effect interface.

## Unreleased — developer signing, PC-bound DLLs

- Developer signing key (Ed25519): create once, passphrase-protected backup, import on other developer devices. Configurations are signed when locked, published or sealed. Builds with the repository variable `DIVIORA_SIGNING_PUBKEY` play only signed configurations (Windows engine and phone player); CI verifies an unsigned configuration is refused.
- Generate DLL can seal a configuration for one PC (by Device ID); it plays normal sound on any other PC. CI tests both.
- Comment lines are removed from configurations before they leave the developer panel.
- README: features and protection overview.

## Unreleased — phone plays 7.1 configurations with their tone

- The phone chose the plain-stereo layout for configurations written for 7.1 speakers because their loudness change scored as "the biggest change"; only 9 of the configuration's stages ran and the tone shaping (on centre / surround channels) was dropped. The plan now scores tone and channel mixing, not loudness, and uses the 7.1 layout (folded to stereo) when the configuration runs more of its lines there.
- Audio Diagnosis lists every layout tried with its stage count, and notes when only the loudness changes.

## Unreleased — Generate DLL

- Developer panel: **⚙ Generate DLL** downloads a copy of the engine DLL with the current configuration sealed (encrypted, tamper-rejecting) inside it. The engine reads a sealed configuration from its own file and then ignores config.dvr. Covered by a new CI self-test.
- The engine DLL is published with each test build (used by Generate DLL on phones).

## Unreleased — phone applies device-specific configuration sections

- Phones now evaluate `If:` / `Device:` conditions with the device names named in the configuration, choosing the one that changes the sound most, so configurations written for a particular PC's speakers are no longer skipped on the phone.
- Configurations pushed from the developer PC carry a `# DivioraTargetDevice:` comment (ignored by Equalizer APO) so phones follow the same sections as that PC.
- Audio Diagnosis on phones now shows how many stages run and which device name the conditions were evaluated for.

## Latest test build

- **Phone:**
  - The configuration's main device section and its surround routing (folded down to stereo) are now used, so the sound changes as on the PC.
  - Verify and Audio Diagnosis work on phones.
- **Analysis panel:** live frequency-response graph.
- **Developer:**
  - Active Installations overview.
  - Graded security alerts.
  - Processed audio and video downloads in the Video & URL player.

- **Phone:**
  - The player now applies the configuration. Device blocks are no longer skipped.
  - Lock Config works, with the configuration stored encrypted on the phone.
  - The app no longer sits under the status bar or the navigation bar.
  - Windows-only tools are hidden.
- **Consumers:** processing and watermark status are hidden; a small dot on the cover shows it instead. Download Processed Audio is developer-only.
- **Security:**
  - New security alerts for the developer (local and licence server).
  - The developer session locks after 15 minutes idle.
  - Track names are escaped, so a file name can no longer inject script.
- **Watermark:**
  - Clip-mode detection.
  - The watermark lines always apply to every output.
  - The audit report uses the selected track.
- **UI:** line icons replace the emoji; the playlist remove button stays visible with long names.

## 0.2.0 (unreleased)

### System-wide audio (Windows)
- New native APO, loaded by Windows audio (`audiodg.exe`) on the speakers' composite
  stream-effect list, the way Equalizer APO works. It supports COM aggregation, which Windows
  audio requires; earlier builds refused it and were never instantiated.
- The APO reads the encrypted, locked configuration itself and reloads it live. Errors fall
  back to pass-through.
- Install, verify and uninstall with an exact backup and restore of speaker settings and registry
  permissions. Diagnostics: `-Diagnose`, DebugView logging, canary build.
- Retired: the VB-Cable bridge service and the registry hacks that replaced driver permissions.

### Watermark
- Frequency-signature watermark keyed with the Signature ID, or an uploaded audio clip.
  Time window, interval, auto mode (only under music), and detection in files.

### App
- Removed the password backdoors. First-run password setup, recovery key and salted PBKDF2.
- Download Processed Audio renders EQ + watermark to WAV. Reports no longer leak the configuration.
- Measured analysis values (peak gain, latency, init time, CPU).
- Licence activation, invite tokens and configuration publishing through the licence server.

### Distribution
- Licence and configuration server (one ID = one device, invites, revocation, versioned configs).
- Background sync service applies the developer's updates automatically.
- Single NSIS installer (app + APO + service) and signed automatic app updates.
- Windows CI on every push; release workflow on version tags.
- Documentation: user manual, developer guide, licence, third-party notices, security policy.
