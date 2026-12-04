# Tamuco

End-to-end encrypted messenger: a Rust client (Windows desktop, Android
mobile) and a Rust server. All traffic is authenticated Noise
(`Noise_XX_25519_ChaChaPoly_BLAKE2s`) over TCP, with a proof-of-work
challenge guarding the handshake.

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

## Configuration

The client config is plain JSON; unknown fields are ignored and missing
fields get defaults. Highlights:

- `window.*` — initial size/position, resizable.
- `layout.*` — server rail / chat list widths, compact breakpoint.
- `compact.*` — the compact overlay window (desktop).
- `appearance.theme` / `appearance.themes_dir` — theme name and folder.
- `appearance.ui_scale` — UI scale (0.5..3.0; Android defaults to 1.35,
  desktop to 1.0).
- `profile.*` — default nickname/avatar; `servers[].profile` overrides
  per server.
- `servers[]` — name, host, port, username, client UUID, pinned server
  key, auto-connect.

## Protocol docs

See [`src/protocol/README.md`](src/protocol/README.md) — packet tables
([`docs/packets.md`](src/protocol/docs/packets.md)) and stream/file
transfer semantics ([`docs/stream.md`](src/protocol/docs/stream.md)).

## CI

- `.github/workflows/build.yml` — builds and tests on every push/PR:
  client-desktop (Windows), server (Windows + Linux), three Android APKs
  (arm64-v8a, armeabi-v7a, universal), all in `--release` profile.
- `.github/workflows/release.yml` — on a `v*` tag (or manually) builds
  the same set and publishes a GitHub Release. Android APKs are signed
  with the keystore stored in GitHub secrets
  (`ANDROID_KEYSTORE_BASE64` / `_PASSWORD` / `_KEY_PASSWORD` /
  `_ALIAS`); without those secrets (e.g. fork PRs) a throwaway dev
  keystore is generated in the pipeline instead. Releases also attach a
  `SHA256SUMS.txt` with checksums of every binary and APK.
