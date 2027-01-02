# Plugin architecture

Status: **API v1 and the stable cdylib ABI implemented**. The wire reservation,
server host, client host, UI event delivery and the dynamic loader exist in
code. `PluginHost::new(Vec<Box<dyn Plugin>>)` remains the seam every loader
targets; the shipped loader scans a directory of native modules. Starter
templates live in separate repositories (§3.5); nothing here depends on them.

Decision (2026-12-07, updated 2026-12-09):

- How plugins are **loaded** is now defined for the first implementation: an
  in-process `cdylib` with a C-ABI vtable and an explicit ABI version check.
  The API boundary stays independent of the loader, so a WASM or
  out-of-process host can replace the loader without changing plugin code.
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

- server: `server::plugins` re-exporting the manifest/capability types and the
  host traits; `Context` is the only way a plugin reaches `data`, `files`,
  `router` or `handlers` helpers;
- client: `client::plugins` re-exporting the host, command queue, event type and
  declarative UI slot types.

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
| `server` | only the server | listed in `Server::PluginAdverts` (UI hint) | client needs nothing; it just sees effects |
| `both` | both | server advertises `plugin_id` and `required`; client answers with `PluginHello` | plugin decides: `optional` (run server-side only) or `required` (refuse connection) |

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
  Once the session is `FULL`, the server sends
  `PluginAdverts { api, plugins, required }` and the client replies with
  `PluginHello { api, plugins }` listing the ids it actually loaded. If a
  required id is missing, the server sends `PluginRequired` and closes the
  session; otherwise the plugin runs. The reverse direction (a client refusing
  a server without its required plugin) is symmetric and planned, not wired
  yet.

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

### 3.3 Loader (implemented)

- Shared discovery lives in `plugin_loader`; the client and server adapters live
  in `client::plugins::loader` and `server::plugins::loader`.
- The loader scans one directory (sorted by path for stable hook order) for the
  platform extension: `.dll` on Windows, `.so` on Linux/Android, `.dylib` on
  macOS. It resolves the entry symbol, validates the ABI prefix, creates one
  handle and wraps it into the side's `Plugin` trait.
- The `libloading::Library` is kept inside the wrapper and destroyed only after
  the plugin handle. A plugin object can never outlive its library.
- A missing directory, an empty directory, a library with no entry symbol, a
  version mismatch, an unknown capability or a constructor failure is logged
  and skipped. `load_host` falls back to `PluginHost::empty()`, so startup never
  aborts because of a plugin.
- Config: the client section is `plugins` in `tamuco-client.json`
  (`{ "enabled": false, "directory": "plugins" }`); a relative path is resolved
  next to the config file. `client::plugins::load_from_config` returns an empty
  host when `enabled` is false. The server field is `plugins_dir` in
  `remuco-server.config` (default `"plugins"`). Discovery is disabled by default
  on the client.
- Android uses the same loader; the SDK crate is pure Rust and `libloading`
  wraps the platform `dlopen`. If a future NDK refuses the dependency, the
  loader modules are gated to non-Android and `PluginHost` is unchanged.

### 3.4 Stable ABI (v1)

The ABI lives in the standalone workspace crate `crates/tamuco-plugin-sdk`. It
does **not** depend on `tamuco`, so a plugin never links the host.

- Entry symbol: `tamuco_plugin_v1`, a function with the signature
  `unsafe extern "C" fn() -> *const PluginVTable`.
- `PluginVTable` is `#[repr(C)]` with `abi_version: u16`, a reserved `u16`, a
  `size: u32` and `create`, `destroy`, `call` function pointers over an opaque
  `*mut c_void` handle.
- `abi_version` is `1`. A host refuses a different version and a vtable smaller
  than its own prefix; appended vtable fields and new operation numbers are the
  only allowed changes. The manifest also carries `api` and is checked against
  `PLUGIN_API_VERSION`.
- No Rust trait objects, `String`, `Vec` or references cross the C boundary.
  Requests and answers are postcard blobs. Strings and collections live inside
  the blobs.
- Buffer protocol: the host first calls with `output = null, output_cap = 0`;
  the plugin returns the full answer length and writes nothing. The host rejects
  lengths above `MAX_BLOB` (64 KiB), allocates that many bytes and calls again.
  A negative return is an error code; an unknown operation returns
  `UNKNOWN_OP`. Inputs and answers are hard-capped on both sides.
- Panics: the SDK shim wraps every operation and the destructor in
  `catch_unwind`, returning `PANIC` instead of unwinding into the host.
- `Manifest { id, name, api, required, capabilities: Vec<String> }` is read
  before any hook. Unknown capability strings are rejected by the host; the
  plugin is skipped with a log line.
- Plugin authors implement the safe `PluginImpl` trait and call
  `export_plugin!(Type)`. The macro builds the vtable and exports the symbol.

Capability enforcement stays at the host wrapper boundary. On the client, a
`SendText` command is dropped unless the manifest holds `messages.write`, and a
`SetComposerText` is dropped without `ui.composer`; settings are only requested
with `ui.settings`. On the server, a draft rewrite requires `messages.write`, a
rejection requires `messages.reject`, and the ABI exposes no state access, so
capability-gated `Context` operations remain available only to in-process
plugins.

Explicitly deferred: exact manifest *file* format (the ABI manifest is read from
the module), package signing, dependency resolution between plugins, remote
install/update flow, hot reload and sandboxing.

### 3.5 Template repositories

Starter plugins live in **separate repositories**:

- `tamuco-server-plugin` — server shape: message hook using `messages.read`
  (and `messages.write` for the rewrite) with unit tests for its pure
  filtering logic. <https://github.com/nesquikcode/tamuco-server-plugin>
- `tamuco-client-plugin` — client shape: manifest, one command, one event hook
  and a settings section. <https://github.com/nesquikcode/tamuco-client-plugin>

Rules:

- Both depend on `tamuco-plugin-sdk` as a **git** dependency pinned to the ABI
  v1 commit of this repository (`rev = "e3f2255"`); the SDK is not published on
  crates.io. Moving the ABI means bumping that rev in each template.
- Each template is an independent Cargo package with its own `Cargo.lock`,
  `.gitignore` and a GitHub Actions workflow that builds the cdylib on Windows,
  Linux and macOS. No workspace inheritance and no build coupling with this
  repo: CI here does not build them, and a template break only shows up in its
  own workflow.
- Local development against a checkout uses a
  `[patch."https://github.com/nesquikcode/tamuco"]` entry (or a plain
  `path = "../tamuco/crates/tamuco-plugin-sdk"` dependency); the patch is
  removed before publishing.

## 4. Open API v1 (the contract)

### 4.1 Server side

Host passes a context per call; a plugin never stores it across calls. The
fields `state`, `router` and the granted capability list are private, so every
access goes through a capability check.

```rust
pub struct Context<'a> {
    pub caller: Uuid,              // authenticated user acting now
    pub access: ConnectionAccess,
    pub now_ms: u64,               // server clock
    pub log: &'a Logger,           // always allowed
    // private: &mut ServerVars, &RouterHandle, &[Capability]
}
```

Allowed operations (capability in brackets):

| Operation | Notes |
|---|---|
| `chat(uuid) -> Option<&ServerChat>` | `messages.read` |
| `chats_for(user) -> Vec<&ServerChat>` | `messages.read` |
| `user(uuid) -> Option<&ServerUser>` | `users.read` |
| `messages(chat) -> Option<&[ServerMessage]>` | `messages.read` |
| `send(recipient, Server) -> bool` | `net.send`; queued, never blocks |
| `send_message(chat, client_msg_id, content, formatting, attachments) -> Result<AcceptedMessage, String>` | `messages.write`; goes through core validation, dedup, ordering and broadcast |
| `files_dir() -> Option<&Path>` | `files.read` |
| `has_capability(Capability) -> bool` | always |

Hooks (each optional, called in load order, panics caught and logged):

| Hook | Arguments | Core default |
|---|---|---|
| `on_startup` | `&mut Context` | – |
| `on_message_before_accept` | `&mut Context`, `&mut NewMessage` → `HookOutcome` | accept |
| `on_message_after_accept` | `&Context`, `&ServerMessage` | – |
| `on_chat_created` | `&Context`, `&ServerChat` | – |
| `on_plugin_packet` | `&mut Context`, `&[u8]` → `PluginReply` | no reply |
| `on_shutdown` | `&mut Context` | – |

Rules: hooks are synchronous; the handshake, authentication, registration and
key recovery stay core-only. A rejection is only honoured when the plugin holds
`messages.reject`. A `NewMessage` rewrite is applied before the canonical
message is stored. Planned but not wired yet: `on_user_joined` /
`on_user_left`, files write access, a per-hook deadline.

### 4.2 Client side

UI thread owns all state; plugin code never touches gpui. A plugin returns
commands and declarative slots, and the view applies them.

Implemented command enum:

```rust
pub enum Command {
    SendText { chat: Uuid, text: String },
    SetComposerText { chat: Uuid, text: String },
    Notify { text: String },
    OpenChat { chat: Uuid },
    RefreshChats,
}
```

`MainView::sync_plugins` drains `Server::Plugin` payloads from the network queue
at the start of every frame, calls `Plugin::on_server_event`, and applies the
returned commands in order. `SendText` only runs when the target chat is
currently open; everything else is a no-op otherwise.

Implemented UI slot types: `SettingsSection { title, rows }` with
`SettingsRow::Text` / `SettingsRow::Button { label, command }`. Only plugins
holding `ui.settings` are asked for sections. Rendering lives in
`src/client/frames/settings/plugins.rs` (`plugins_body` / `plugins_section`):
the standalone «Плагины» page (`SettingsPage::Plugins`, opened from the drawer)
shows a note that loading is configured in the config file, one block per loaded
manifest (`name`, `#id · API <api>`), then each section's title and its rows —
`Text` as a muted note, `Button` as a small primary button that dispatches
`MainView::apply_plugin_command(command, ..)`. The page is read-only besides the
plugin's own buttons: `plugins.enabled` and `plugins.directory` come from the
config file and the page never rewrites them; a disabled config or an empty
directory shows a hint naming the switch/path. Planned slot types:
`ComposerCommand`, `MessageBadge`, `Panel(PanelId)`.

Planned read API (snapshot, cloned, not exposed yet): `chats()`, `messages(chat)`,
`status()`, `config()`, `plugin_config()`, `self_uuid(server)`.

Slots will obey the existing product rules: media ≤75% pane width, icons drawn
via `canvas`/`PathBuilder`, debug-only content stays behind dev builds.

## 5. Wire compatibility (implemented)

- Reserved variants, appended to the end of the postcard enums:

  ```rust
  Client::PluginHello { api: u16, plugins: Vec<PluginId> }
  Client::Plugin { plugin_id: u16, payload: Vec<u8> }
  Server::PluginAdverts { api: u16, plugins: Vec<PluginAdvert>, required: Vec<PluginId> }
  Server::PluginRequired { missing: Vec<PluginId> }
  Server::Plugin { plugin_id: u16, payload: Vec<u8> }
  Server::PluginError { plugin_id: u16, reason: String }
  ```

- `PluginAdverts` is sent **encrypted**, right after the session is registered,
  not in the plaintext handshake. A server with no plugins sends nothing, so
  peers that predate this feature see a byte-identical stream. Once a server
  loads any plugin it requires a peer that understands the advert frame; there
  is no down-negotiation to the old wire format.
- The client answers with `PluginHello` once it has received the advert frame;
  a missing `required` id produces `PluginRequired` and closes the session with
  a readable reason.
- Unknown `plugin_id` → `PluginError`, connection stays open.
- Payloads are capped at `MAX_PLUGIN_PAYLOAD` (64 KiB) and adverts at
  `MAX_PLUGIN_ADVERTS` (64).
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

1. **Seams** – module split; done.
2. **Protocol reservation** – done: `Plugin`/`PluginHello`/`PluginAdverts`/
   `PluginRequired`/`PluginError`, payload limits, postcard roundtrip tests.
3. **Server API + host** – done: `server::plugins` (`Plugin`, `PluginHost`,
   `Context`, capabilities, panic isolation), hooks wired into message accept,
   chat creation and packet dispatch; adverts + required-plugin enforcement.
   The dynamic loader is implemented and the server binary uses
   `server::plugins::load_host`.
4. **Client API + delivery** – done: `client::plugins` (`Plugin`, `Command`,
   `ServerEvent`, `SettingsSection`), `NetState` push queue/adverts/hello,
   `MainView` host that drains events and applies commands.
5. **Loader + stable ABI** – done: `tamuco-plugin-sdk`, `libloading` scan and
   wrappers, example plugin, config keys, settings section rendering
   (`frames/settings/plugins.rs`) and the client loader wired into
   `MainView::new` (`frames/main/state.rs` calls
   `client::plugins::load_from_config` with the config's `plugins.enabled` and
   resolved plugin directory before the first frame, then queues
   `PluginHost::startup()` commands). Composer command buttons and message
   badges are next.
6. **Sandbox option** – replaceable loader (WASM/out-of-process) if needed.

## 8. Implemented surface (v1)

| Path | What is there |
|---|---|
| `protocol::plugin` | `PluginId`, `PluginAdvert`, `PluginManifest`, `Capability`, `PLUGIN_API_VERSION`, `MAX_PLUGIN_PAYLOAD`, `MAX_PLUGIN_ADVERTS`, `payload_fits` |
| `server::plugins` | `Plugin`, `PluginHost`, `Context`, `NewMessage`, `HookOutcome`, `PluginReply`, `PluginDispatch` |
| `client::plugins` | `Plugin`, `PluginHost`, `ServerEvent`, `Command`, `SettingsSection`, `SettingsRow` |
| `client::plugins::loader` | `load_plugins`, `load_host`, `load_from_config` (scan, ABI validation, capability filtering, `SendText` guard) |
| `server::plugins::loader` | `load_plugins`, `load_host` (same scan, capability-guarded draft rewrite/reject) |
| `plugin_loader` | shared library scan, entry-symbol resolution, version/size check, `NativePlugin` lifetime |
| `tamuco-plugin-sdk` | ABI types, `PluginVTable`, postcard invocation, buffer negotiation, `PluginImpl`, `export_plugin!` |
| `tamuco-plugin-example` | `cdylib` example: manifest, settings section, server-event echo |
| `client::net` | `PluginPush`, `PluginAdvertsState`, `take_plugin_pushes`, `plugin_adverts`, `plugin_required`, `set_installed_plugins` |
| `client::frames::main` | `sync_plugins` drains pushes per frame and applies `Notify`/`OpenChat`/`SetComposerText`/`SendText`/`RefreshChats`; `MainView::new` loads the host via `load_from_config` and queues `startup()` commands |
| `client::frames::settings::plugins` | Plugins page: loaded manifests plus the declarative `SettingsSection` rows (`Text` note, `Button` command) |

Still missing on purpose: composer command buttons, message badges, local
client-only transforms, hot reload, a manifest file parser, signing and
sandboxing. Starter templates are maintained in separate repositories (§3.5) —
`tamuco-server-plugin` and `tamuco-client-plugin` — on the same pinned SDK
revision.

## 9. Non-goals for this round

- No sandbox, signing, manifest *file* parser, dependency resolution or hot
  reload yet (the in-memory ABI manifest and the directory loader are the
  current contract).
- No composer/badge rendering (the declarative settings section renders on the
  Plugins page); no local client-only transforms; no UI used by the example
  plugin beyond the declarative settings section.
- No change to persistence formats and no change to the behaviour of a server
  or client that loads zero plugins.
