# Wire packets

Tamuco speaks one framed, postcard-encoded protocol over TCP. Every
conversation starts with a challenge/response and a Noise XX handshake;
after that all payloads are Noise transport-messages inside the same
framing.

## Frame format

Every packet — plain or encrypted — is written as:

```
u32 BE  payload length        (1..=65535)
bytes   payload
```

- The length prefix is big-endian and must be non-zero.
- `MAX_FRAME_LEN = 65535` (`u16::MAX`), so one framed payload always fits
  inside one Noise message.
- Plaintext payloads (handshake only) are the postcard bytes of a
  `Client` / `Server` variant.
- Encrypted payloads are the Noise ciphertext; the plaintext is the
  postcard bytes plus Noise's 16-byte AEAD tag.

## Handshake

1. Client connects, sends `Client::ConnectionRequest {}` (plain).
2. Server answers `Server::ChallengeRequest(ServerChallenge)` or rejects
   with `Server::ConnectionReject { reason }` (plain).
3. Client solves the proof of work and sends
   `Client::ChallengeResponse(ChallengeResponse)` (plain).
4. Server answers `Server::ConnectionAccept(ServerMetadata)` or rejects
   (plain).
5. Noise XX handshake, initiator (client):

   ```
   -> e
   <- e, ee, s, es
   -> s, se, payload(16-byte client UUID || 1-byte role)
   ```

   The UUID and [`ConnectionRole`] ride in Noise message 3, so the server
   can bind a session or a bulk file-transfer socket to the right user
   without a follow-up packet.

   Pattern: `Noise_XX_25519_ChaChaPoly_BLAKE2s`. The client may pin the
   server's static key; a mismatch aborts with `ServerKeyMismatch`.

6. First encrypted packet: `Server::ConnectionAccess(ConnectionAccess)`
   or `Server::ConnectionReject { reason }`.

`ConnectionAccess` is one of:

- `RECOVERY` — the client's Noise key is unknown; only
  `Client::KeyRecovery` is accepted until the key is rebound to the UUID.
- `REGISTERING` — first ever login for this UUID; only
  `Client::SetRecovery` is accepted until the recovery secret is set.
- `FULL` — normal session; all packets allowed.

## Session packets (encrypted)

### Client → Server

| Variant | Meaning |
| --- | --- |
| `ClientInfo { nickname, version }` | Display name + build, after FULL access |
| `GetChats` | Full chat list for this user |
| `GetUsers { chat }` | Members of one chat |
| `GetUserByUsername { username }` / `GetUserByUUID { uuid }` | Look up one member |
| `GetChatHistory { chat, before, limit }` | One page of history; newest when `before = None`, ascending, capped by `limit` |
| `SendMessage { client_msg_id, chat, content, formatting, attachments }` | New message; `client_msg_id` echoes back to the author |
| `CreateChat { name, unique_name, description, avatar_sha256, members }` | Create a chat |
| `UploadFile { sha256, offset, total_size, data }` | One chunk of a content-addressed file |
| `RequestFile { sha256, offset }` | Ask for a file chunk |
| `SetUserAvatar { avatar_sha256 }` | Set/clear own avatar (digest already uploaded) |
| `SetUsername { username }` | Set/clear the unique handle |
| `GetChatPreviews { chats }` | Latest message per chat for the list |
| `PluginHello { api, plugins }` | Plugin ids loaded by the client; answers `PluginAdverts` when FULL |
| `Plugin { plugin_id, payload }` | Opaque payload for one server plugin (≤ `MAX_PLUGIN_PAYLOAD`) |

### Server → Client

| Variant | Meaning |
| --- | --- |
| `Chat(ClientChat)` / `ChatList { chats }` | Single chat / list response |
| `UserList { users }` / `User(ClientChatMember)` | Member list / one member |
| `ChatHistory { chat, history, has_more }` | History page; `has_more` = older messages exist |
| `NewMessage { message, client_msg_id }` | Push to all members; `client_msg_id` is `Some` only on the author's connection |
| `SendMessageRejected { client_msg_id, chat, reason }` | Send failed |
| `NewChat(ClientChat)` / `ChatCreationFailed(reason)` | Create result |
| `ChatMemberInfoUpdated`, `ChatMemberAvatarUpdated`, `ChatMemberUsernameUpdated` | Member profile pushes |
| `FileUploaded { sha256, total_size }` | Upload complete and verified |
| `FileChunk { sha256, offset, more, data }` | One chunk of a download; `more` = another chunk follows |
| `FileNotFound { sha256 }` / `FileError { sha256, reason }` | Download failure |
| `UserAvatarUpdated`, `UsernameUpdated`, `UsernameRejected` | Own-profile pushes |
| `ChatPreviews { previews }` | Preview response |
| `PluginAdverts { api, plugins, required }` | Server plugin list, sent encrypted right after the session is registered; omitted when empty |
| `PluginRequired { missing }` | A `required` `both` plugin is absent on the client; the session closes after this packet |
| `Plugin { plugin_id, payload }` | Reply from one server plugin |
| `PluginError { plugin_id, reason }` | Unknown plugin id or a plugin-side failure; the session stays open |

## UUID views

Messages, chats and members carry a *real* UUID on the server. Clients
never see other users' real UUIDs: each viewer receives a per-chat
*virtual* UUID for everyone else, while their own identity keeps the real
UUID. [`ServerChat::to_client`] and [`ServerMessage::to_client`] build
these per-viewer projections; `ClientChatMember::is_user` matches either
form.

## Limits

See [`crate::protocol`] for the authoritative constants; the important
ones are `MAX_CHATMESSAGE_SIZE` (8192 bytes of text), `MAX_NICKNAME_SIZE`
(64), `MAX_USERNAME_SIZE` (32, min 2, ASCII `[A-Za-z0-9_.-]`),
`MAX_MESSAGE_ATTACHMENTS` (8), `MAX_FILE_SIZE` (1 GiB),
`FILE_CHUNK_SIZE` (60 KiB) and `MAX_CHAT_HISTORY_MESSAGES` (32, with a
48 KiB byte budget per page).

The protocol version is `PROTOVER = 2`; incompatible changes bump it.
