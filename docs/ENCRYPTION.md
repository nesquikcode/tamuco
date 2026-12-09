# Encryption architecture

Status: **P0 (at-rest envelope) and P1 (OS-keystore master key) implemented
2026-12-09. End-to-end message encryption is out of scope.** This document
describes what Tamuco protects and, more importantly, what it does not.

## 1. Decision

Tamuco encrypts server persistence at rest with a server-held master key `MK`.
It does **not** encrypt message bodies end to end. The server process and its
plugins see plaintext message bodies while the server is running.

This follows from the plugin model: server plugins run in the server process and
may read and modify chats, users, messages and files through the host API. An
E2E design would either break those plugins or force the plaintext somewhere
else on the server. At-rest encryption can protect an offline copy; it cannot
protect a running process or native code inside it.

The trust model is therefore: **the server and its plugins are trusted code**.
If plugins are untrusted, isolation must happen outside the encryption layer
(separate OS account, container or VM), not inside it.

## 2. Threat model

What at-rest encryption buys:

| Adversary | Result |
| --- | --- |
| Stolen disk, backup or offline image of the server | `remuco-server.data` and `files/<sha256>.meta` need `MK`; without it the chat database and file metadata are unreadable. Attachment bytes are plaintext (see below). |
| Read-only access to the data directory of a running server | The same ciphertext as above. `MK` is not stored in the data directory when the OS keystore works, though the same OS user can usually ask the keystore for it. |
| Database dump handed to a third party | State and metadata are ciphertext. Attachment bytes are plaintext, and the dump still reveals file sizes, hashes and existence. |
| Network observer | Already handled by the Noise transport; unchanged. |

What it does **not** buy:

- **No protection against a compromised server process.** A debugger, memory
  dump, malicious plugin or code execution in the server sees plaintext
  messages, user records, chat membership and transport keys.
- **No protection against a malicious plugin.** Plugins are native dynamic
  libraries loaded into the server process. The capability system limits which
  host functions they call, but native code can still read process memory and
  files available to the server user. Once loaded, a plugin is inside the trust
  boundary.
- **No attachment confidentiality on disk.** `files/<sha256>` bytes stay
  plaintext. Only their small JSON `.meta` sidecar is encrypted.
- **No client-side secrecy.** Caches, downloaded media, the pending outbox and
  the client key file are not vault-encrypted. The client disk is protected by
  the OS account, not by this scheme.
- **No forward secrecy per message**, no protection against traffic analysis,
  and no way to hide the size or timing of traffic.
- **No metadata secrecy while the server runs.** Search, previews, moderation,
  push text and plugin access to bodies all operate on plaintext in memory.
- **No recovery from losing `MK`.** Losing it makes the persisted state
  unreadable until the key is restored from a separate backup or supplied
  through `TAMUCO_MASTER_KEY`.

UI and documentation must not claim "the server cannot read messages" or
"end-to-end encrypted". That is false for this architecture.

## 3. At-rest envelope

The same versioned envelope protects the state blob and the file metadata:

```text
"TMCD" || version u8 || nonce [u8; 24] || XChaCha20-Poly1305(ciphertext)
aad = "TMCD" || version
```

- `remuco-server.data` uses `MK` directly.
- `files/<sha256>.meta` uses `HKDF-SHA256(MK, "tamuco/meta/v1")`, so a blob
  swapped between the two kinds cannot be decrypted with the other key.
- Every save writes a temporary file and renames it atomically, so a crash
  never leaves a partially written state.
- An old plaintext data file still loads, then is rewritten encrypted
  immediately through the same path. Encrypted data is never rewritten as
  plaintext.

Attachment bytes are explicitly outside this envelope. They remain
content-addressed by their plaintext SHA-256 so uploads, resume and
deduplication keep working.

## 4. Server master key

`MK` is 32 bytes. It is resolved exactly once at startup in this order:

1. `TAMUCO_MASTER_KEY` — exactly 64 hex characters. Intended for containers,
   CI and recovery. The server warns that the value is visible in the process
   environment and inherited by child processes.
2. The OS keystore entry for this data directory.
3. `remuco-server.master` next to the data file — the legacy fallback, created
   with 32 random bytes and mode `0600` on Unix.
4. Generate a new key only when there is no encrypted data to protect.

A key is never generated for a data file that already starts with the envelope
magic. Doing so would turn a recoverable "key missing" into a misleading
wrong-key error.

### OS keystore

The server uses the `keyring` crate (v4, synchronous v1 API), which maps to:

- Windows Credential Manager;
- macOS Keychain;
- the freedesktop Secret Service on Linux (pure-Rust `zbus` backend).

The entry is stored under the stable service name `tamuco-server`. The
username is the lowercase hex SHA-256 of the canonical data file path. The
secret value is the 32-byte key encoded as 64 lowercase hex characters.

Consequences of the per-path namespace:

- Two different data directories have different keystore entries and never
  accidentally share a key.
- Moving or renaming the data directory changes the username. Because the data
  is already encrypted, the server then refuses to start instead of generating
  a new key. Supply the old key through `TAMUCO_MASTER_KEY` or copy the
  keystore entry to the new username.
- Copying the data directory to another machine does not copy the keystore
  entry. Supply `MK` separately.

New keys are written to the OS keystore whenever it is available. The key file
is only used when the keystore is unavailable or fails a write.

### Legacy key-file migration

When the keystore has no entry but `remuco-server.master` exists, the server:

1. writes the key to the keystore;
2. reads it back and verifies that the stored value matches;
3. renames the file to `remuco-server.master.imported`;
4. logs a warning that the imported copy can be removed.

If the write fails, the server keeps using the file and logs the reason. If the
read-back differs, startup fails: leaving a corrupt entry behind would break the
next start, and silently falling back to the file would hide it. If the rename
fails after a successful import, the server uses the keystore entry and warns
that the old plaintext file must be removed manually.

The `.imported` file is a plaintext copy of the key. Delete it after confirming
that the server starts from the keystore entry and that the key is backed up
separately.

### Failure behaviour

| Situation | Behaviour |
| --- | --- |
| Malformed `TAMUCO_MASTER_KEY` | Startup error. |
| Keystore unavailable, legacy key file present | Warn, use the file. Never fall back to plaintext data. |
| Keystore unavailable, plaintext data, no key file | Generate a key into the file and warn. |
| Keystore unavailable, encrypted data, no key file | Refuse to start; do not generate or overwrite anything. |
| Keystore contains a malformed value | Startup error; do not fall back to a file. |
| Keystore write succeeds but read-back differs | Startup error. |
| Keystore works but a legacy file also exists | Keystore wins. |

Linux servers without a Secret Service (headless containers, minimal images)
hit the file fallback with a clear warning. For those deployments, either mount
a working Secret Service or provide `TAMUCO_MASTER_KEY` and keep it outside the
data directory.

The backend is behind a trait. Unit tests use an in-memory fake and never touch
a real credential store; one optional round-trip test against the real
keystore is marked `#[ignore]`.

## 5. Plugins and plaintext at runtime

Server plugins are loaded as native libraries and receive the live server
state. They can read message bodies, usernames, chat membership, timestamps and
file metadata. This is the intended design: server-side search, previews,
notifications, moderation and integrations need the content.

- At-rest encryption is transparent to plugins: the server decrypts the state
  during load, and plugins see the resulting plaintext.
- The `messages.read` capability now clearly means "read plaintext message
  content", not "read ciphertext".
- A plugin that is compromised or malicious can exfiltrate everything the
  server can read. The capability API is an access-control convenience, not a
  sandbox.
- Plugin configuration and logs are plaintext unless the plugin encrypts them
  itself. Plugins should not log message bodies or secrets.
- If untrusted code must run, isolate the whole server (or the plugin) with OS
  controls: a dedicated user, container, VM, restricted filesystem and
  restricted network. Encryption at rest does not help once the code is in the
  process.

Any future content encryption would require a different architecture in which
plugins do not receive plaintext, for example an out-of-process plugin broker
with an explicit encrypted-data protocol. That is not planned here.

## 6. Explicitly out of scope

The following were considered and dropped; do not implement them as part of
this scheme:

- **E2E identity keys, chat keys and wrapped key envelopes.** Incompatible with
  in-process plugins reading plaintext bodies.
- **Encrypted message bodies and formatting runs.** Same reason.
- **Attachment byte encryption and ciphertext-addressed uploads.** Files stay
  plaintext content-addressed; only `.meta` is encrypted. Encrypting them would
  be a separate protocol and storage change.
- **Client vault, encrypted caches, thumbnails and outbox.** The client trusts
  the OS account for local data.
- **Server-side search/previews/moderation removal.** These features keep
  working because the server has plaintext.

The existing password/recovery path is unchanged by this work and is not an
encryption boundary. It still stores a password-equivalent verifier, so an
offline attacker with that data can attempt guessing; that is a separate
authentication-hardening problem, not at-rest message encryption.

## 7. Phases

- **P0 — at-rest envelope (implemented).** Encrypted state and `.meta` files,
  HKDF domain separation, atomic saves, legacy load plus immediate rewrite,
  missing-key refusal, and tests for the "no silent downgrade" rule.
- **P1 — OS-keystore master key (implemented).** Keystore lookup and storage,
  per-data-directory namespace, legacy-file import with read-back verification
  and rename, clear fallback logging, mock-backend tests and an ignored real
  keystore test.
- **No P2/P3 content-encryption phases.** E2E, attachment encryption and the
  client vault are out of scope for the reasons above.

## 8. Operational notes

- Back up `MK` separately from the data directory. A backup of
  `remuco-server.data` without the key is useless.
- Keep `TAMUCO_MASTER_KEY` out of shell history, process listings where
  possible, and child-process environments. Prefer the OS keystore.
- After a legacy import, verify startup once, then delete
  `remuco-server.master.imported`.
- The keystore entry is bound to the canonical data path. Moving the data
  directory requires supplying the old key explicitly or recreating the
  keystore entry under the new path.
- Losing `MK` loses chats, users, messages and file metadata. Attachment bytes
  remain readable because they are not encrypted.
- A stolen data directory still reveals attachment bytes, file sizes, hashes
  and any plaintext plugin configuration or logs.

## 9. Open decisions

- Whether production Linux servers should refuse to start without an OS
  keystore or `TAMUCO_MASTER_KEY`, instead of allowing the file fallback.
- How to isolate untrusted plugins: dedicated process with an IPC broker,
  container, or VM; and what the capability protocol should look like then.
- Whether attachment bytes ever need encryption. If so, it needs a separate
  design that keeps uploads and plugin access coherent.
- Better ergonomics for moving a data directory and its keystore namespace.
