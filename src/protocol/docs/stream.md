# Connections and streams

Tamuco runs over one TCP connection per role. A user normally keeps a
**session** connection for chat traffic and may open several
**file-transfer** connections to move files in parallel without pushing
messages off the session.

## Roles

`ConnectionRole` is carried as the trailing byte of Noise message 3:

| Byte | Role | Purpose |
| --- | --- | --- |
| `0` | `Session` | Primary connection: requests, responses, pushes |
| `1` | `FileTransfer` | Only `RequestFile` / file responses |

The server uses the role to register the socket: a file-transfer socket
never replaces the user's session socket, so pushes keep arriving on the
session while transfers run.

## Session traffic

The client API is synchronous and request/response based: each `Client`
packet gets exactly one `Server` packet back. `Api::send` serializes one
packet, encrypts it as one Noise message, writes one frame, then reads
one frame, decrypts it and deserializes it.

Notifications (`Api::notify`, e.g. `ClientInfo`) are write-only: no
response is expected, but the server may push packets back at any time.
Session workers drain pushes with `Api::recv` / `Api::try_recv` between a
request and its response. `try_recv` peeks with a short timeout so a
partially received frame is never consumed by the probe.

## File transfer

Files are content-addressed by their SHA-256 digest.

**Upload** (`Client::UploadFile`): the client sends one chunk per frame.
`offset` is the byte offset within the file; the final chunk carries
`total_size`, which lets the server close and verify the upload. The
server answers `FileUploaded { sha256, total_size }` on success.

**Download** (`Client::RequestFile`): the client asks for a chunk at
`offset`. The server replies with `FileChunk { sha256, offset, more,
data }`; `more = true` means another chunk follows at the next offset.
`FileNotFound` / `FileError` report failures.

Chunk size is `FILE_CHUNK_SIZE` (60 KiB) — comfortably below
`MAX_FRAME_LEN` once postcard + Noise overhead are subtracted. The
server enforces `MAX_FILE_SIZE` (1 GiB) while reading chunks.

## I/O timeouts

- TCP connect: 10 s.
- Read/write on a session: 10 s.
- `try_recv` poll: 20 ms.

Any read or write error tears down the session: the client drops the
socket and marks the connection closed, and the next `connect` re-runs
the full handshake.
