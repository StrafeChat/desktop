# StrafeChat/desktop - AGENTS.md

The desktop app. The workspace `AGENTS.md` (principles, terminology) applies here in full; this
file covers what is particular to this repository. `README.md` has the detail.

## Two shells

- **Windows and macOS run on Tauri 2** (`src-tauri/`), **Linux on Electron** (`electron/`),
  both around the same web client (`web/`, a submodule of StrafeChat/web.strafe.chat).
- Linux is on Chromium because WebKitGTK cannot carry an end-to-end encrypted call
  (`docs/linux-voice.md`). Do not move it back to WebKitGTK until a shell can pass the call
  tests below, and never make a call "work" by letting it run unencrypted.
- A feature that lives in the shell is written twice: Rust in `src-tauri/`, JavaScript in
  `electron/` (main process plus `preload.js`). Keep the two behaving the same - the same
  files in the same config directory (`chat.strafe.desktop`: `accounts.json` owner-only;
  `prefs.json`, which the page saves whole from Settings -> Desktop; `activity.json`, owner-only,
  game sharing per account plus hidden, renamed and added games - read and written only by the
  shell's games handlers and never folded into `prefs.json`, where a Desktop-settings save would
  wipe the hide list), the same defaults, the same Settings. Game detection reads one list,
  `games.json` at the repository root (Electron ships it via `extraResources`, Tauri builds it in
  with `include_str!`), and both shells' tests run the shared cases in `test/games/` (its
  README says how). Known gap: on macOS, `sysinfo` reads each same-user process's argument
  buffer (KERN_PROCARGS2) whenever it lists processes; the shell takes only the path from it and
  never parses, keeps, logs or sends the rest. Listing with libc (`proc_listallpids`,
  `proc_pidinfo`, `proc_pidpath`) would avoid even that read.
- Listening activity ("Listening to X") is the same shape: off per account until turned on
  (`music.json`, its own owner-only file beside `activity.json`), and while off no player is
  looked at. Linux reads MPRIS with `busctl` (`electron/src/music`; no D-Bus library, and no
  feature without busctl), skipping browsers and Electron apps; Windows reads the system media
  controls and takes only an allowlist of music apps (a browser's session is usually a video,
  and Firefox's app id is an opaque hash), with no cover art since SMTC gives no address; macOS
  asks Spotify and Music over Apple events with a JXA script (`NSAppleEventsUsageDescription` in
  `Info.plist`, the automation entitlement in `Entitlements.plist`). All three keep one start
  time per play so polling does not resend it, and report a paused player as nothing.

- Global voice shortcuts (mute, deafen, leave, push-to-talk) are set by the page
  (`web/src/stores/globalShortcuts.ts`) only during a call and only with the setting on, off by
  default. The shell listens for exactly the combinations it was given and nothing else: never a
  keyboard hook, an evdev reader or anything that could see other typing. Windows polls those
  keys (`src-tauri/src/shortcuts.rs`), macOS sets system hotkeys, Linux asks the GlobalShortcuts
  portal (`electron/src/shortcuts`, its own small D-Bus client) and falls back to Electron's
  `globalShortcut` on X11, which reports no release and so has no push-to-talk. The portal only
  answers an app with a `.desktop` file; an AppImage gets a hidden one the first time.

- Single sign-on comes back to the app through a one-shot loopback listener on `127.0.0.1`
  (`electron/src/ssoLoopback.js`, `src-tauri/src/sso.rs`; RFC 8252): the instance's
  `/auth/sso/callback` page forwards the code to it from the system browser. It only carries
  `code`, `state` and `error` back; the page finishes the sign-in with the binding it kept, so
  never let the listener do anything with what it receives, bind it to anything but loopback,
  or keep it open past its one request.

## The bridge contract

- The page reaches the Electron shell only through `window.strafeDesktop`, whose contract is
  `web/src/desktop/electronBridge.ts` and whose implementation is `electron/preload.js`. Change
  both together and ship them in the same release; bump the contract's `version` when a
  member changes meaning. `web/src/desktop/native.ts` is the one place that picks a shell.
- The page stays sandboxed (context isolation, no Node). The preload exposes the contract and
  nothing else.

## Releasing

- The version lives in `package.json` and `src-tauri/Cargo.toml` only. `electron/package.json`'s
  is never shipped: the build scripts pass the root one to electron-builder.
- Prerelease Windows builds use NSIS only: MSI cannot encode labels such as `beta.1`.
  Stable builds retain NSIS and MSI. `check-release.mjs` emits `windows_bundles` for both CI
  and release packaging; keep the application's SemVer identity intact.
- Root package-lock metadata and Cargo.lock must agree too; `node scripts/check-release.mjs`
  checks the release identity before builds.
- A `v<version>` tag runs `.github/workflows/release.yml`: Tauri builds Windows and macOS and
  drafts the release with `latest.json`; the `linux` job builds and signs the AppImage, deb and
  rpm; `linux-release` attaches them and adds their entries to `latest.json`.
- macOS bundles are signed ad hoc (`bundle.macOS.signingIdentity: "-"`) until there is an
  Apple Developer ID, and the workflow fails if the app inside a `.dmg` does not pass
  `codesign --verify --strict` or lacks the microphone and camera entitlements. Never ship an
  unsigned Mac bundle: macOS reports it as damaged and offers no way to open it (issue #1).
- Keep the Linux artifact names (`Strafe_<v>_amd64.AppImage`, `Strafe_<v>_amd64.deb`,
  `Strafe-<v>-1.x86_64.rpm`), the package name `strafe` and the executable `strafe-desktop`:
  strafe.chat/download, the feed script, CI and in-place upgrades from older installs all
  depend on them.

## Update feed and signing

- One feed for both shells: `latest.json` on the latest release. Every file it lists is
  minisign-signed with the updater key and bound to its version - `tauri build` does that for
  the Tauri bundles, `tauri signer sign --app-version <v>` for anything else.
- The public key is in two places that must match: `plugins.updater.pubkey` in
  `src-tauri/tauri.conf.json` and `electron/src/updateKey.js` (a test checks). Never relax
  signature checks in either updater, and never ship an entry that does not verify.
- `scripts/linux-update-feed.mjs` refuses a feed whose signatures, file names or versions do
  not line up. Fix the build, not the check.

## Testing

- Unit tests: `npm --prefix electron test` (node:test; name files `*.test.js` or `*.test.mjs`).
- Calls: the harness in `docs/linux-voice.md` ("How this was tested"). Measure what the app
  plays (null sink + `parec`), not whether a track decoded, and prove encryption on the wire
  with hidden subscribers that do not decrypt. A call change on Linux is done when it passes
  there, on a packaged build as well as `npm run linux`.
- Packaging: `npm --prefix electron run build:dir` gives the unpacked app in
  `electron/dist/linux-unpacked/`. Check sandbox changes on a system that restricts user
  namespaces (Ubuntu 24.04), with the AppImage and with the deb.

## Agent skills

### Issue tracker

Issues live in this repository's GitHub Issues (`StrafeChat/desktop`), worked with the `gh` CLI; external PRs are not triaged. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default roles, each label named after its role: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `GLOSSARY.md` and `docs/adr/` at the repository root, created when a term or decision is settled. See `docs/agents/domain.md`.
