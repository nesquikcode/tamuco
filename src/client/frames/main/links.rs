//! In-client `tamuco://` deep links: routing a tapped link to a chat, the
//! media viewer, or a prefilled add-server dialog.
//!
//! Parsing lives in [`crate::client::links`]; this module only resolves a
//! validated target against the live config and network state.

use std::sync::Arc;

use gpui::{Context, Window};
use uuid::Uuid;

use crate::client::config::{ClientConfig, ProfileConfig, ServerConfig, hex_32};
use crate::client::frames::media_viewer;
use crate::client::frames::server_dialog::{DialogField, ServerDialogDraft};
use crate::client::links::{AccountLink, TamucoLink};
use crate::client::net::{NetGlobal, NetState};
use crate::protocol::chat::ClientChat;

use super::*;

impl MainView {
    /// Opens a validated `tamuco://` target. Unknown chats or media are
    /// logged and otherwise ignored: the app must not crash or block on a
    /// stale link.
    pub(crate) fn open_tamuco_link(
        &mut self,
        link: TamucoLink,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The tap came from a message bubble, so any open bubble menu is stale.
        self.context_menu = None;
        match link {
            TamucoLink::Chat(chat) => self.open_chat_link(chat, window, cx),
            TamucoLink::Media(sha) => self.open_media_link(&sha, window, cx),
            TamucoLink::Server { host, port } => {
                self.open_server_link(&host, port, window, cx);
            }
            TamucoLink::Account(account) => self.open_account_link(account, cx),
        }
        cx.notify();
    }

    /// Switches to the server that knows `chat`, then opens that chat like a
    /// pickup from the chat list.
    fn open_chat_link(&mut self, chat: Uuid, window: &mut Window, cx: &mut Context<Self>) {
        let server_count = cx.global::<ClientConfig>().servers.len();
        let net = cx.global::<NetGlobal>().net.clone();
        let lists: Vec<Arc<Vec<ClientChat>>> =
            (0..server_count).map(|index| net.chats(index)).collect();
        let Some(server_index) = chat_server(&lists, chat) else {
            eprintln!("tamuco: chat {chat} is not known on any configured server");
            return;
        };
        if self.selected_server != Some(server_index) {
            self.select_server(server_index, cx);
        }
        self.select_chat(chat, window, cx);
    }

    /// Finds the server and chat holding a blob, then opens the viewer on it.
    fn open_media_link(&mut self, sha: &str, window: &mut Window, cx: &mut Context<Self>) {
        let server_count = cx.global::<ClientConfig>().servers.len();
        let net = cx.global::<NetGlobal>().net.clone();
        let Some((server_index, chat)) = media_location(&net, server_count, sha) else {
            eprintln!("tamuco: media {sha} is not loaded in any chat");
            return;
        };
        if self.selected_server != Some(server_index) {
            self.select_server(server_index, cx);
        }
        self.select_chat(chat, window, cx);
        self.open_media_viewer(Some(server_index), sha, cx);
    }

    /// Opens the add-server dialog prefilled with the link's address. The
    /// dialog's own auto-connect toggle is left at its default; the deep link
    /// never connects by itself.
    fn open_server_link(
        &mut self,
        host: &str,
        port: u16,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut draft = ServerDialogDraft::new();
        draft.host_port = server_address_field(host, port);
        draft.field = DialogField::Address;
        draft.focused = true;
        self.server_dialog = Some(draft);
        self.begin_open_overlay();
        self.focus_text_input(window, cx);
    }

    /// Adds a server exported by another device. The link already carried the
    /// client Noise key, so `save_client_key` runs first: once the config entry
    /// exists the worker may connect immediately and that key must be in place.
    /// Re-importing the same account updates the existing entry instead of
    /// creating a second worker for the same identity.
    fn open_account_link(&mut self, account: AccountLink, cx: &mut Context<Self>) {
        let net = cx.global::<NetGlobal>().net.clone();
        if let Err(err) = net.save_client_key(account.uuid, account.key) {
            eprintln!("tamuco: account link: {err}");
            return;
        }

        let imported = imported_server(&account);
        let outcome = {
            let config = cx.global_mut::<ClientConfig>();
            let existing = config.servers.iter().position(|server| {
                server.address() == imported.address() && server.client_uuid == Some(account.uuid)
            });
            let previous = existing.map(|index| config.servers[index].clone());

            let index = match existing {
                Some(index) => {
                    config.servers[index] = imported;
                    index
                }
                None => {
                    config.servers.push(imported);
                    config.servers.len() - 1
                }
            };
            config.normalize();
            let server = config.servers[index].clone();

            match config.save() {
                Ok(()) => Ok((index, server, existing.is_some())),
                Err(err) => {
                    match previous {
                        Some(previous) => config.servers[index] = previous,
                        None => {
                            config.servers.pop();
                        }
                    }
                    Err(err)
                }
            }
        };

        match outcome {
            Ok((index, server, existed)) => {
                if existed {
                    net.update_server(index, server);
                } else {
                    net.add_server(index, server);
                }
                self.select_server(index, cx);
            }
            Err(err) => eprintln!("tamuco: account link: failed to save config: {err}"),
        }
    }
}

/// Config entry described by an account link. The avatar is deliberately not
/// transferred: nick and username are the whole profile a link can carry.
fn imported_server(account: &AccountLink) -> ServerConfig {
    ServerConfig {
        name: account.name.clone(),
        host: account.host.clone(),
        port: account.port,
        username: account.username.clone(),
        profile: account.nickname.as_ref().map(|nickname| ProfileConfig {
            nickname: Some(nickname.clone()),
            avatar: None,
        }),
        client_uuid: Some(account.uuid),
        pinned_server_key: account.pinned_server_key.map(hex_32),
        auto_connect: true,
    }
}

/// Index of the first server whose chat list contains `chat`.
pub(crate) fn chat_server(lists: &[Arc<Vec<ClientChat>>], chat: Uuid) -> Option<usize> {
    lists
        .iter()
        .position(|chats| chats.iter().any(|known| known.uuid == chat))
}

/// Server and chat holding a media blob, searching stored history and the
/// outbox of every chat on every configured server.
fn media_location(net: &NetState, server_count: usize, sha: &str) -> Option<(usize, Uuid)> {
    for server_index in 0..server_count {
        // The outbox belongs to the whole server; filter it per chat instead of
        // cloning it for every chat in the loop.
        let pending = net.pending_messages(server_index);
        for chat in net.chats(server_index).iter() {
            let messages = net.messages(server_index, chat.uuid);
            let chat_pending: Vec<_> = pending
                .iter()
                .filter(|message| message.chat == chat.uuid)
                .cloned()
                .collect();
            let found = media_viewer::collect_media(&messages, &chat_pending, server_index)
                .iter()
                .any(|item| item.sha256.eq_ignore_ascii_case(sha));
            if found {
                return Some((server_index, chat.uuid));
            }
        }
    }
    None
}

/// Address text put into the add-server dialog. IPv6 hosts are bracketed,
/// matching what the dialog's parser accepts.
fn server_address_field(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(uuid: Uuid) -> ClientChat {
        ClientChat {
            uuid,
            name: String::new(),
            unique_name: None,
            description: None,
            avatar_sha256: None,
            members: Box::new([]),
        }
    }

    #[test]
    fn chat_server_picks_the_server_that_knows_the_chat() {
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        let lists = vec![Arc::new(vec![chat(first)]), Arc::new(vec![chat(second)])];
        assert_eq!(chat_server(&lists, first), Some(0));
        assert_eq!(chat_server(&lists, second), Some(1));
        assert_eq!(chat_server(&lists, Uuid::new_v4()), None);
        assert_eq!(chat_server(&[], first), None);
    }

    #[test]
    fn server_dialog_prefill_uses_host_and_port() {
        assert_eq!(
            server_address_field("example.com", 8080),
            "example.com:8080"
        );
        assert_eq!(server_address_field("127.0.0.1", 9000), "127.0.0.1:9000");
    }

    #[test]
    fn server_dialog_prefill_brackets_ipv6_and_parses_back() {
        let field = server_address_field("::1", 8080);
        assert_eq!(field, "[::1]:8080");
        let parsed = crate::client::frames::server_dialog::parse_host_port(&field).unwrap();
        assert_eq!(parsed, ("::1".to_string(), 8080));
    }

    #[test]
    fn account_link_imports_identity_without_an_avatar() {
        let uuid = Uuid::new_v4();
        let account = AccountLink {
            host: "example.com".to_string(),
            port: 9000,
            name: "Example".to_string(),
            username: Some("alice".to_string()),
            nickname: Some("Алиса".to_string()),
            uuid,
            key: [3; 32],
            pinned_server_key: Some([5; 32]),
        };

        let server = imported_server(&account);
        assert_eq!(server.name, "Example");
        assert_eq!(server.address(), "example.com:9000");
        assert_eq!(server.client_uuid, Some(uuid));
        assert_eq!(server.username.as_deref(), Some("alice"));
        assert_eq!(
            server.profile,
            Some(crate::client::config::ProfileConfig {
                nickname: Some("Алиса".to_string()),
                avatar: None,
            })
        );
        assert_eq!(server.pinned_server_key, Some(hex_32([5; 32])));
    }
}
