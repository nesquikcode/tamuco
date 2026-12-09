# Encryption architecture

Status: **P0 (at-rest envelope) implemented 2026-12-09; phases P1–P4 are
design only.** This document is the plan for the chosen hybrid model:
**end-to-end message content plus at-rest encryption of server metadata**. It
is deliberately split into shippable phases; nothing here changes the wire
protocol until phase 1.

## 1. Decision and threat model

The chosen model is the hybrid one: message bodies and attachments are
encrypted on the client and the server never holds the key; chat list,
members, timestamps and file names are encrypted on disk with a server master
key that stays outside the data directory.

What this buys:

| Adversary | Result |
| --- | --- |
| Stolen disk, backup or offline image of the server | Nothing readable: metadata decrypts only with the master key, content never decrypts without client keys. |
| Read access to the data directory of a running server | Same as above: the master key is not in that directory. |
| Full compromise of the running server process | **Content stays unreadable** (no key on the server). **Metadata is readable** while the server runs. |
| Database dump handed to a third party | Ciphertext only. |
| Network observer | Already handled by the Noise transport; nothing new. |

What it does not buy, and must be stated in the UI:

- A malicious server can lie about chat membership and add itself to a chat.
  Message content still requires an honest member to wrap the chat key for it,
  but a client that accepts the wrapped key cannot tell a real member from a
  server-controlled one. Mitigation: a per-chat **verification code** the
  members compare out of band, plus a visible "members changed" badge.
  This is a known limit of the model and is not fixed by encryption alone.
- Metadata is readable while the server runs. Search, moderation, link
  previews, push text and plugin access to bodies are therefore server-side
  features that go away for encrypted chats.
- No forward secrecy per message: one chat key per epoch. Rotating on every
  message costs a wrap per recipient and is not worth it at this scale.
- Traffic analysis (sizes, timing, who talks to whom) is unchanged.

## 2. Key hierarchy

```
identity key pair (per client device)   X25519, exists today as the Noise key
  └─ wrapped locally by the recovery password (Argon2id KEK)
chat key CK(chat, epoch)                random 32 bytes, created by a member
  └─ wrapped to each member's identity public key (HPKE)
file key (chat, epoch, file)            HKDF(CK, "file" || ciphertext_sha256)
server master key MK                    OS keystore / operator passphrase
```

**Identity.** The client already keeps a persistent 32-byte Curve25519 static
key at `remuco-client.key` and registers its public half on first connect
(`protocol::api::keys`). Do not reuse those bytes directly for E2E: derive a
separate pair with HKDF-SHA256 from the static key and the label
`tamuco/e2e/identity/v1`, so a weakness in one use does not leak into the
other. The public E2E key is published in the user record next to the existing
`pubkey`.

**Chat key.** `CK(chat, epoch)` is 32 random bytes, created by the member that
creates the chat or performs a membership change. It encrypts bodies with
XChaCha20-Poly1305, a fresh 24-byte nonce per message, and an AAD that binds
the message to its context so a ciphertext cannot be replayed into another
chat, epoch or author slot:

```
aad = chat_uuid || epoch (u32 LE) || sent_at (u64 LE) || author_virtual_uuid
```

The author's own copy keeps `author_real_uuid`; recipients only see the
virtual id, which is what the AAD uses, so a member cannot claim another
author's message.

**Wrapping.** Wrap with HPKE (RFC 9180, `X25519_HKDF_SHA256`,
`HKDF_SHA256`, `ChaCha20Poly1305`, base mode). Per member and epoch the server
stores an opaque blob:

```
KeyEnvelope { chat_uuid, epoch: u32, member_uuid, blob: Vec<u8> }
```

The server only checks size limits and that the writer is a chat admin. It
cannot open the blob.

**Recovery password.** Today the server stores `secret_hash` and the client
can recover access from the password alone, which means the server holds a
password-equivalent secret and an offline attacker can brute-force it, then
recover the identity key. Phase 3 replaces this with OPAQUE (`opaque-ke`):
the server stores a registration record and never sees a verifier that allows
offline guessing. Until then the password path keeps the current behaviour
and the doc must say so.

## 3. Wire and storage format

Postcard encodes structs positionally, so **a new field cannot be appended to
an existing struct**. Add new types and leave old ones untouched.

- `SealedBody { epoch: u32, nonce: [u8; 24], ciphertext: Vec<u8> }` appended
  as a new optional field in a *new* message type; the old
  `ServerMessage`/`ClientMessage` stay as they are for legacy chats.
- The plaintext body is the postcard of `{ text: String, formatting: Vec<TextFormatting> }`
  so formatting runs stay inside the ciphertext.
- `ClientMessage` gains a sibling `EncryptedMessage` variant in a new
  `protocol::e2e` module; the packet enum gets new appended variants rather
  than changed payloads (the append-only rule already noted in
  `protocol::chat::message`).
- Attachments: the client encrypts the file bytes, then uploads them and
  stores `file_sha256` **of the ciphertext**. The server keeps verifying
  chunks against that hash, so uploads, resume and deduplication behave as
  before; only the input is already encrypted. File key:
  `HKDF-SHA256(CK, "tamuco/file/v1" || ciphertext_sha256)`, nonce in the
  wrapping metadata. Previews stay inside the message body (already small).
  Consequence: identical files in two chats are stored twice.

Persisted server state gets a versioned envelope instead of a new field:

```
"TMCD" || version u8 || nonce [u8; 24] || XChaCha20-Poly1305(state)
aad = "TMCD" || version
```

`decode_server_data` keeps its legacy fallbacks; the envelope is tried first,
and an old plaintext file still loads, then is rewritten encrypted immediately
through the same atomic temp-file + rename path as every later save. New
`PersistedMessageV2` records carry `sealed: Option<SealedBody>` and an empty
`content` for encrypted chats.

## 4. Server master key (metadata at rest)

`MK` is 32 bytes. The preferred sources keep it outside the data directory; the
P0 file fallback does not, and the server warns about that on startup:

1. `TAMUCO_MASTER_KEY` environment variable (hex) when set — for containers
   and CI. Log a warning that it is visible in the process environment.
2. OS keystore: DPAPI on Windows, Android Keystore on Android, and on Linux
   the freedesktop secret service when available. **Not implemented yet.**
3. Otherwise `remuco-server.master` (mode 0600, created on first start) next to
   the data file. The server logs a warning that it sits inside the data
   directory (it is never placed inside the `files/` content directory), and it
   refuses to start when the data is already encrypted but the key file is
   missing.

P0 implements steps 1 and 3 only. Because the fallback key file lives next to
the data it protects, the server logs a warning that copying the data directory
also copies the key; the keystore step is the remaining gap. A legacy plaintext
data file with no key file gets a freshly generated key and is upgraded; an
already-encrypted file with no key file is a startup error, never a new key.

Losing `MK` loses metadata but not message content; losing the client keys
loses content but not the chat list. Document both. In P0 message bodies still
live inside `remuco-server.data`, so losing `MK` makes the whole blob
unreadable until the key is restored from a backup.

The whole `remuco-server.data` blob is encrypted as one unit: it is already
rewritten atomically on every change (`state::save`), so there is no partial
record to protect. File metadata files get the same envelope with a separate
derived key (`HKDF(MK, "tamuco/meta/v1")`) so a swapped blob cannot be
interpreted as another kind.

Configuration, logs and the Noise key file stay as they are; they contain no
chat data. Plugin configuration is plugin-owned and documented as plaintext.

## 5. Client-side state

Decrypted data on the client is already reachable by anyone with the unlocked
device. Still, phase 2 removes plaintext caches from disk:

- A random **vault key** per install, wrapped by the platform keystore
  (Android Keystore / DPAPI) and by the recovery password as a fallback.
- Thumbnail cache, downloaded media and the pending outbox are encrypted with
  the vault key. The outbox matters: it holds unsent plaintext today.
- The client key file is wrapped by the password-derived KEK, not written raw.

## 6. What changes for features and plugins

- Server plugins with `messages.read` see `SealedBody` only. The capability
  stays, but it now means "read metadata and ciphertext". The doc and the
  capability description must say it.
- Server-side search, previews, notifications with text and moderation stop
  working for encrypted chats. Client-side link previews replace the server
  path.
- Chat list and members still work: they are metadata.
- The updater and settings are unaffected.

## 7. Phases

Each phase is independently shippable and must have tests for the "no silent
downgrade" rule: a build that cannot decrypt must report an error, never fall
back to plaintext.

- **P0 — at-rest envelope (implemented).** Encrypted `remuco-server.data` and
  `.meta` files, master key lookup order above, legacy load + rewrite, a
  migration test that round-trips an old file. No protocol change. Protects
  stolen disks today.
- **P1 — identity keys + chat keys.** Derive the E2E pair, publish it, add
  `KeyEnvelope` storage and the admin-side wrap, encrypt new message bodies in
  new chats behind a per-chat `encrypted` flag. Legacy chats keep working.
- **P2 — attachments and client vault.** Ciphertext-addressed uploads, vault
  key for caches and the outbox.
- **P3 — password hardening.** OPAQUE registration/login, identity key wrapped
  by the password-derived KEK, verification-code UI.
- **P4 — migration of history.** Admin-triggered re-wrap of old epochs and an
  optional client re-upload pass for legacy plaintext bodies. Until it runs,
  legacy messages stay plaintext on disk and the server warns about it.

## 8. Open decisions

- HPKE crate versus a hand-rolled X25519 + AEAD wrap. Prefer a reviewed HPKE
  implementation; both sides are Rust, so the dependency is shared.
- Rotation policy: membership change only (proposed) or a time-based rekey.
- How much history a newly added member can read: nothing before their epoch
  (proposed), or an admin re-wrap.
- Whether `MK` may fall back to a file inside the data directory when no
  keystore exists, or the server refuses to start without one of the first two
  options.
- Client vault on Linux, where there is no keystore and no DPAPI.
