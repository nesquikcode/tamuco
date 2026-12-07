# Plugin architecture (design notes)

Status: **design only**. No plugin loader, ABI or registry exists in code yet.
This document exists so the module layout keeps the right seams.

Decision (2026-12-07):

- How plugins are **loaded** is intentionally unspecified. No manifest format,
  no dylib/wasm/process choice is committed.
- What must exist is an **open API** for working with the client and the server.
  Everything below describes that contract and the structural rules that keep
  it implementable later.
- Client plugins in v1 get **behaviour + UI slots** (declarative panels/sections,
  no arbitrary gpui code).

## 1. Principles

1. **API first, loader last.** Any loading scheme (config list, dylib, wasm,
   separate process) must be able to expose the same API. Nothing in the core
   may depend on a loader.
2. **Same domain types as the core.** Plugins manipulate `protocol::chat`
   types (`ServerChat`, `ClientMessage`, `Attachments`, `ServerUser`) and a
   restricted set of `protocol::packets` variants. No parallel model.
3. **Core stays authoritative.** Authentication, challenge, registration, key
   recovery, `sent_at` ordering, dedup and file hashing are never delegated.
4. **Additive only.** New packet variants go at the end of the postcard enums;
   new struct fields are optional with serde defaults. Old peers ignore what
   they do not know.
5. **No hidden globals.** Host state is passed in explicitly (see `Context`
   below), so a plugin can be moved to another thread or process later without
   rewriting it.
6. **Three plugin kinds** (Minecraft/Exteragram-style): client-only,
   server-side, client+server. Each kind has defined discovery, advertisement
   and missing-plugin policy; the core protocol must work with none installed.

## 2. Module seams (already in place)

| Layer | Modules | Role in the plugin story |
|---|---|---|
| Wire format | `protocol::packets`, `protocol::chat`, `protocol::api` | Stable data types. Extensions travel as opaque payloads; plugins never patch framing/encryption. |
| Server dispatch | `server::handlers`, `server::router` | Single decision point per packet and single delivery point. Becomes hook/registry lookup. |
| Server state | `server::data` | Narrow mutable access to chats/users/messages. |
| Server storage | `server::files` | Content-addressed files stay authoritative; plugins may derive, not rename. |
| Client transport | `client::net` (`dispatch_push`, workers) | Single ingest for pushes; plugin events reuse it. |
| Client UI | `client::frames` (`main` router, `chat`, `menu`, `settings`) | Becomes slot-based instead of hard-coded call sites. |
| Config | `client::config`, `server::data::config` | `plugins` section with unknown-field tolerance. |

When a plugin API module is added, it is a **façade**:

- server: `server::api` re-exporting the allowed subset of `data`, `files`,
  `router` and `handlers` helpers, plus host traits;
- client: `client::api` re-exporting `net` queries/commands and UI slot types.

No new state is introduced by these façades; they only narrow what external
code is allowed to touch.

## 3. Loading: dynamic modules

Plugins are **dynamically loaded modules**, not compile-time features: the host
scans a plugin directory, loads what it finds, and can unload/reload without
restarting the server or the client. Inspiration: Minecraft server plugins and
Exteragram's Python plugins — a folder per plugin, its own config, a lifecycle
and an event/hook model.

Chosen constraints (loading mechanism itself stays replaceable):

- **Unit of distribution**: one directory per plugin, e.g.
  `plugins/<plugin-name>/` containing the module file, `plugin.toml` and a
  writable data directory of its own.
- **Discovery**: scan at startup; optional rescan on demand (client: settings
  page; server: console command/signal). No remote download.
- **Dynamic library first**: an in-process `cdylib` with a C-ABI vtable and an
  explicit host-API version check. This matches "dynamically loaded modules"
  and keeps calls cheap. The API boundary is defined so a WASM or out-of-process
  host can replace the loader later without changing plugin code.
- **Lifecycle**: `load` → `enable` → (`disable` → `enable`)* → `unload`.
  Host keeps no pointers into a plugin after `unload`; its timers/threads must
  be joined by the host wrapper.
- **Failure isolation**: panics are caught at the host boundary and disable the
  plugin with a log line; a hook deadline aborts slow plugins. The core keeps
  running exactly as if the plugin were never installed.
- **Versioning**: manifest carries `api = <n>`; host refuses unknown `api` and
  unknown capabilities, and reports the reason in the plugin list UI/log.

## 3.1 Plugin kinds and negotiation

| Kind | Who knows | Advertisement | Missing-peer policy |
|---|---|---|---|
| `client` | only the client | not advertised; server may infer effects indirectly | server ignores it entirely |
| `server` | only the server | optional capability hint in `ServerMetadata` (for UI hints) | client needs nothing; it just sees effects |
| `both` | both | server advertises `plugin_id`; client reports the set it has | plugin decides: `optional` (run server-side only) or `required` (refuse connection) |

Rules per kind:

- **Client-only** plugins may transform local rendering, composer content and
  outgoing text/attachments. They must stay within the normal protocol: a
  template plugin that emits a recognizable pattern is fine; the server never
  needs to know the plugin exists. They must not send raw plugin packets.
- **Server-only** plugins change server state and observable behaviour
  (nicknames, roles, chat policy). The client does not need to install them.
  If the server advertises an id the client does not know, the client hides the
  related UI and keeps working.
- **Client + server** plugins share a stable `plugin_id` and payload schema.
  During the handshake the server advertises
  `plugin_ids: Vec<u16>` + `required_ids: Vec<u16>`; the client replies with
  the ids it actually loaded. If a required id is missing:
  - `required` → server rejects the session with a human-readable reason
    (dedicated close reason, not a generic error), or
  - `optional` / configured off → the server disables that plugin for this
    client and continues.
  The reverse direction is symmetric: a client whose `both` plugin is
  `required` may refuse to continue against a server without it.

`plugin_id` allocation: 16-bit id from the manifest, checked for collisions at
load; the plugin name is the stable identity, the id is only the wire tag.

## 3.2 Loader-agnostic rules

- Host is constructed once per side and owns plugin instances; plugins never
  register global statics.
- A plugin runs with only the API object it is given: no `RouterHandle`,
  `TcpStream` or gpui entities, no filesystem assumptions beyond its own
  directory.
- Capability grants are passed at construction, so a sandbox that cannot grant
  a capability can still host the same plugin module.
- If no plugin loads, the core starts and behaves exactly as today.

Explicitly deferred: exact manifest schema, package signing, dependency
resolution between plugins, remote install/update flow.

## 4. Open API v1 (the contract)

### 4.1 Server side

Host passes a context per call; a plugin never stores it across calls.

```rust
pub struct Context<'a> {
    pub caller: Uuid,              // authenticated user acting now
    pub access: ConnectionAccess,
    pub state: &'a mut ServerVars,
    pub files: &'a FileStore,      // read/metadata only
    pub log: &'a Logger,
    pub now_ms: u64,
}
```

Allowed operations (capability in brackets):

| Operation | Notes |
|---|---|
| `chat(uuid) -> Option<&ServerChat>` | `messages.read` |
| `chats_for(user) -> Vec<&ServerChat>` | `messages.read` |
| `user(uuid) -> Option<&ServerUser>` | `users.read` |
| `messages(chat, limit) -> &[ServerMessage]` | `messages.read` |
| `send(recipient, Server)` | `net.send`; queued, never blocks |
| `send_message(chat, author_limit, text, attachments) -> Result<AcceptedMessage>` | `messages.write`; goes through core validation, dedup and ordering |
| `reject(reason)` | only inside `on_message_before_accept` |
| `has_file / file_len / read_metadata` | `files.read` |
| `log` | always |

Hooks (each optional, ordered, traced by plugin id):

| Hook | Arguments | Core default |
|---|---|---|
| `on_startup` | `&mut ServerVars` | – |
| `on_message_before_accept` | `&mut Context`, `&mut NewMessage` | accept |
| `on_message_after_accept` | `&Context`, `&AcceptedMessage` | – |
| `on_chat_created` | `&Context`, `&ServerChat` | – |
| `on_user_joined` / `on_user_left` | `&Context`, `chat`, `user` | – |
| `on_shutdown` | `&ServerVars` | – |

Rules: hooks are synchronous and bounded by a host deadline; hooks never run on
the handshake path; plugin-originated messages are validated by the same code
path as client-originated ones.

### 4.2 Client side

UI thread owns all state; plugin code may run on a worker and submit commands.

```rust
pub enum Command {
    SendMessage { chat: Uuid, text: String, attachments: Vec<PathBuf> },
    SetComposerText { chat: Uuid, text: String },
    Notify { level: Level, text: String },
    OpenPanel { panel: PanelId },
    RefreshChats,
}
```

Read API available to plugins (snapshot, cloned):

- `chats() -> Vec<ClientChat>`, `messages(chat) -> Vec<ClientMessage>`
- `status() -> Vec<ServerStatus>`, `config() -> &ClientConfig` (read-only),
  `plugin_config() -> serde_json::Value`
- `self_uuid(server) -> Option<Uuid>`

UI slots (declarative, no gpui handles cross the API):

- `SettingsSection { title, rows: Vec<Row> }`
- `MessageBadge { chat, message, label, color }`
- `ComposerCommand { label: String, command: Command }`
- `Panel(PanelId)` with rows/buttons that emit `Command`

Slots obey the existing product rules: media ≤75% pane width, icons drawn via
`canvas`/`PathBuilder`, debug-only content stays behind dev builds.

Push handling: `Server::Plugin { plugin_id, payload }` is routed to the owning
client plugin; the same command queue is used so the UI never locks.

## 5. Wire compatibility

- Add exactly one reserved variant per direction:

  ```rust
  Plugin { plugin_id: u16, payload: Box<[u8]> }
  ```

  Append to `Client`/`Server` enums only; never reorder existing variants.
- Unknown `plugin_id` → normal error payload, connection stays open.
- `ServerMetadata` gains optional fields: `plugin_protocol: Option<u16>`,
  `plugin_ids: Vec<u16>`, `required_ids: Vec<u16>`. Absence means "no plugin
  support"; the client hides related UI and reports an empty set.
- Missing **required** `both` plugin ends the session with a dedicated,
  human-readable close reason, so the client can show "install plugin X" rather
  than a generic disconnect.
- Persisted data stays forward compatible: `#[serde(default)]`, optional
  fields, no enum discriminants changed.

## 6. Capabilities and trust

Capability strings (granted at construction, enforced by the façade):

`messages.read`, `messages.write`, `messages.reject`, `users.read`,
`net.send`, `files.read`, `files.write` (derived files only), `ui.settings`,
`ui.composer`, `ui.message_badge`, `config.read`.

- Server plugins are operator-installed local artifacts; there is no remote
  plugin download.
- A plugin acts as the authenticated caller and cannot forge authorship.
- Unimplemented `api` version or unknown capability → plugin is skipped with a
  log line, core continues.

## 7. Phases

1. **Seams (now)** – module split only; no plugin code, no new abstractions.
2. **Protocol reservation** – add the `Plugin` variants, metadata advertisement
   and required-plugin close reason behind a default-off feature; old peers
   unaffected.
3. **Server façade + loader** – `server::api`, dynamic module loading from
   `plugins/`, `Context`, `on_message_*` hooks, one example server-only plugin
   and an integration test on the existing handshake harness.
4. **Client façade + slots** – commands, read snapshots, settings section,
   composer command, message badge; client-only plugin loading from the client
   data dir.
5. **Both-kind negotiation** – advertisement/required policy, missing-plugin UI
   and session refusal; one end-to-end example.
6. **Sandbox option** – replaceable loader (WASM/out-of-process) if needed.

## 8. Non-goals for this round

- No loader, manifest parser, ABI or sandbox **implementation in this round**
  (the design in §3 is the target, not current code).
- No behavioural change to packets, persistence or rendering.
- The refactor stays mechanical: seams are where code already is, not new
  layers on top.
