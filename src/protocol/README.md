# Tamuco protocol

Tamuco is a Rust messenger: a **client** (desktop on Windows, mobile on
Android) talks to a **server** over a framed, encrypted protocol. The
transport is Noise-encrypted; message bodies are **not** end-to-end
encrypted — the server and its plugins see plaintext (`docs/ENCRYPTION.md`).

- **Transport**: TCP, one framed packet per Noise message.
- **Noise**: `Noise_XX_25519_ChaChaPoly_BLAKE2s` with client UUID + role
  in handshake message 3.
- **Encoding**: [postcard] (serde), enum variant indices are part of the
  wire format — appending variants is safe, reordering or removing them
  is not.
- **DoS protection**: stateless SHA-256 proof-of-work challenge
  (HMAC-signed with the server secret, ~2 s lifetime) before the
  handshake.
- **Identity**: clients are identified by a Noise static key bound to a
  UUID; recovery secrets rebind a lost key. Other users' real UUIDs are
  hidden behind per-chat virtual UUIDs.

## Documents

- [`docs/packets.md`](docs/packets.md) — frame format, handshake, the
  full `Client` / `Server` packet tables, UUID views and limits.
- [`docs/stream.md`](docs/stream.md) — connection roles, session
  request/response traffic, content-addressed file transfer, timeouts.

## Layout

```
src/protocol/
├── api.rs          Client-side API: handshake, send/recv, key storage
├── challenge/
│   ├── client.rs   Proof-of-work solver
│   └── server.rs   Stateless challenge generator + verifier
├── chat.rs         Chat/message/member/attachment types, permissions
├── packets.rs      Packet structs + Client/Server enums, protocol consts
└── docs/           This documentation
```

`PROTOVER = 2`; incompatible wire changes bump it.

[postcard]: https://docs.rs/postcard
