# Tamuco

A Rust messenger: a GPUI client (Windows desktop, Android mobile) and a Rust
server. All traffic is authenticated Noise
(`Noise_XX_25519_ChaChaPoly_BLAKE2s`) over TCP, with a proof-of-work
challenge guarding the handshake. Server persistence is encrypted at rest with
a server-held master key; message bodies are **not** end-to-end encrypted — the
running server and its plugins see plaintext (see
[`docs/ENCRYPTION.md`](docs/ENCRYPTION.md)).

## Components

| Binary | Platform | Feature | Description |
| --- | --- | --- | --- |
| `client-desktop` | Windows | `client, desktop` | Windowed GPUI client |
| `client-mobile` | Android (arm64-v8a, armeabi-v7a) | `client, mobile` | NativeActivity app (`libtamuco.so`) |
| `server` | Windows, Linux | `server` | Standalone server process |

The client and server share one crate (`tamuco`); the protocol types
live in `src/protocol/` (see [`src/protocol/README.md`](src/protocol/README.md)).

> **Platform status**: the desktop UI currently targets Windows only
> (gpui-pre's Windows backend). Linux/macOS desktop builds are not wired
> up yet. Android is built via `cargo-ndk` + Gradle. There is no iOS
> target yet — `gpui-mobile` has no iOS backend in this snapshot.

## Building

Requires Rust (edition 2024) and, for the Android APK, the Android SDK +
NDK and JDK 17 (see [`android/README.md`](android/README.md)).

```bash
# Server (Windows or Linux)
cargo build --release --features server --bin server

# Desktop client (Windows)
cargo build --release --features client,desktop --bin client-desktop

# Android APK (from android/)
cd android && ./gradlew.bat buildAll   # or the manual cargo-ndk steps
```

### Local build script

[`build.ps1`](build.ps1) wraps the commands above (PowerShell 5.1+, Windows).
Release builds use the cargo `release` profile and sign Android APKs with the
production keystore; debug builds use the cargo `debug` profile and Gradle's
debug key. Artifacts are collected in `dist/<configuration>/` with a
`SHA256SUMS.txt`. Android launcher icons are rendered from
[`assets/tamuco.png`](assets/tamuco.png) into `android/app/src/main/res/mipmap-*`
before Gradle runs; the rendered resources are committed so CI packages the
same icon.

```powershell
# Release: desktop + Android APKs (both ABIs + universal)
$env:ANDROID_KEYSTORE_PASSWORD = '...'
$env:ANDROID_KEY_PASSWORD = '...'
.\build.ps1                     # same as .\build-release.ps1

# Debug: desktop client only
.\build-debug.ps1 -Targets desktop

# One target / one ABI
.\build.ps1 -Targets mobile -Abis arm64-v8a

# Build everything, including the server
.\build.ps1 -Targets all -Configuration Release -Clean
```

Signing options: `-Keystore` (default `$env:ANDROID_KEYSTORE_PATH`, then
`./tamuco-release.keystore`), `-KeystorePassword`, `-KeyPassword`,
`-KeyAlias`. The keystore is never committed (`*.keystore` is gitignored).
`Get-Help .\build.ps1 -Detailed` lists every option; `-DryRun` prints the
commands without running them. Android SDK/NDK, build-tools and the JDK are
discovered from `ANDROID_HOME` / `ANDROID_NDK_HOME` (or the default SDK
location).


## Running

### Server

```
cargo run --release --features server --bin server
```

On first start the server creates:

- `remuco-server.key` — Noise static key + challenge secret (keep private).
- `remuco-server.config` — `{"host": ..., "port": 8080}`.
- `remuco-server.data` — users, chats, messages (JSON).
- `files/` — content-addressed attachment blobs (SHA-256 names).

### Client

```
cargo run --release --features client,desktop --bin client-desktop
```

On desktop the client stores its config at `tamuco-client.json` (next to
the working directory), themes in `themes/`, per-server Noise keys in
`keys/` and downloaded files in `cache/`.

**Android**: config and themes live in the user-visible external dir
`/storage/emulated/0/Android/data/dev.tamuco.client/files/` so they can
be edited with a file manager; keys and the file cache stay in the
private internal app dir.

Attachments: the composer's attach button opens a bottom sheet over the chat.
On Android it lists the device media library in three tabs — «Медиа»
(images/videos), «Музыка» and «Файлы» — backed by MediaStore, so the app asks
for photo/video/audio access at runtime (read-only; Android 13+ Files only
shows MediaStore documents, and the «Обзор…» system picker stays available as a
fallback). On desktop the same sheet scans the user's Pictures, Videos, Music,
Downloads and Documents folders (bounded depth and item count) and also offers
«Обзор…». Up to 8 items can be selected and sent with an optional caption; the
sheet's geometry, animations and performance constraints are documented in
[`docs/UI_KIT.md`](docs/UI_KIT.md) §5 and
[`docs/PERFORMANCE.md`](docs/PERFORMANCE.md) §7.26.

## mucli

[`mucli`](mucli/README.md) is a pure-Python CLI (**`pipx install mucli-cli`**)
that installs, updates, configures and runs the server as a per-user service
(systemd user unit on Linux, Scheduled Task on Windows). It downloads
`server`/`server.exe` from this repository's GitHub releases, verifies
`SHA256SUMS.txt`, and keeps every run in the install home because the server's
files are working-directory relative:

```bash
pipx install mucli-cli
mucli install
mucli service install --now
mucli status
```

Only Linux/Windows x86_64 server artifacts exist. See
[`mucli/README.md`](mucli/README.md) for update, rollback, auto-update, paths
and exit codes.

## Configuration

The client config is plain JSON; unknown fields are ignored and missing
fields get defaults. Highlights:

- `window.*` — initial size/position, resizable.
- `layout.*` — server rail / chat list widths, compact breakpoint.
- `compact.*` — the compact overlay window (desktop).
- `appearance.theme` / `appearance.themes_dir` — theme name and folder. Theme
  files are v2: a `style` (`calm` / `glass` / `compact`), 32 colour tokens
  (19 legacy names plus 13 semantic ones), 12 metrics and the two Glass
  parameters `glass_opacity` (0.40..=1.0, default 0.80) and `glass_matte`
  (0.0..=1.0, default 0.50) — no blur, the matte is a tinted approximation.
  The Appearance page
  offers five presets, seven accent palettes and live colour/radius/density/font
  and Glass opacity/matte editing; older theme files load unchanged and the
  stock legacy default is migrated once (see [`docs/UI_KIT.md`](docs/UI_KIT.md)).
- `appearance.ui_scale` — UI scale (0.5..3.0; Android defaults to 1.35,
  desktop to 1.0).
- `profile.*` — default nickname/avatar; `servers[].profile` overrides
  per server.
- `servers[]` — name, host, port, username, client UUID, pinned server
  key, auto-connect.

## Documentation

- [`docs/ENCRYPTION.md`](docs/ENCRYPTION.md) — at-rest envelope, master key and
  what the encryption does not cover.
- [`docs/PLUGINS.md`](docs/PLUGINS.md) — plugin API, ABI, capabilities and wire
  reservation.
- [`docs/UI_KIT.md`](docs/UI_KIT.md) — client theme v2, UI kit components and
  the vector icon set.
- [`docs/PERFORMANCE.md`](docs/PERFORMANCE.md) — client/renderer performance
  audit, measurement plan and roadmap.
- [`docs/DEBUG_OVERLAY.md`](docs/DEBUG_OVERLAY.md) — dev-builds-only frame
  metrics overlay.

## Protocol docs

See [`src/protocol/README.md`](src/protocol/README.md) — packet tables
([`docs/packets.md`](src/protocol/docs/packets.md)) and stream/file
transfer semantics ([`docs/stream.md`](src/protocol/docs/stream.md)).

## CI

- `.github/workflows/build.yml` — builds and tests on every push/PR:
  client-desktop (Windows), server (Windows + Linux), three Android APKs
  (arm64-v8a, armeabi-v7a, universal), all in `--release` profile.
- `.github/workflows/release.yml` — publishes a GitHub Release:
  - every push to `main` produces a **dev pre-release** versioned
    `dev-<short-sha>-<latest v tag>` (for example
    `dev-e67ecd5-v0.1.0b`); that string is also stamped into the APKs as
    `versionName`, while `versionCode` comes from the workflow run number
  - a `v*` tag (or a manual run on a tag) produces a stable release named
    after the tag; dev builds never replace the repository's latest release

  Both paths build the same set of artifacts. Android APKs are signed
  with the keystore stored in GitHub secrets
  (`ANDROID_KEYSTORE_BASE64` / `_PASSWORD` / `_KEY_PASSWORD` /
  `_ALIAS`); without those secrets (e.g. fork PRs) a throwaway dev
  keystore is generated in the pipeline instead. Releases also attach a
  `SHA256SUMS.txt` with checksums of every binary and APK.
