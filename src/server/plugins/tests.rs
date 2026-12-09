//! Unit tests for the server plugin host: manifest validation, capability
//! gating, moderation hooks, packet routing and panic isolation.

use std::sync::{Arc, Mutex};

use uuid::Uuid;

use crate::logging::logger::{LogLevel, Logger};
use crate::protocol::chat::SizedContent;
use crate::protocol::packets::ConnectionAccess;
use crate::protocol::plugin::{Capability, PluginId, PluginManifest};

use super::{Context, HookOutcome, NewMessage, Plugin, PluginDispatch, PluginHost, PluginReply};

fn log() -> Logger {
    Logger::new("plugin-test", LogLevel::CRIT)
}

fn router() -> crate::server::router::RouterHandle {
    crate::server::router::RouterHandle::new(Arc::new(log()))
}

struct Fake {
    manifest: PluginManifest,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn new(id: PluginId, seen: Arc<Mutex<Vec<String>>>) -> Self {
        Self {
            manifest: PluginManifest::new(id, format!("fake-{id}")),
            seen,
        }
    }
}

impl Plugin for Fake {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn on_message_before_accept(
        &mut self,
        ctx: &mut Context<'_>,
        message: &mut NewMessage,
    ) -> HookOutcome {
        self.seen
            .lock()
            .unwrap()
            .push(format!("{}:{}:{}", ctx.caller, ctx.now_ms, message.text));
        message.text.push_str(" [edited]");
        HookOutcome::Accept
    }

    fn on_plugin_packet(&mut self, _ctx: &mut Context<'_>, payload: &[u8]) -> PluginReply {
        self.seen
            .lock()
            .unwrap()
            .push(format!("packet:{}", payload.len()));
        PluginReply::Reply(payload.to_vec())
    }
}

fn message(chat: Uuid, text: &str) -> NewMessage {
    NewMessage {
        chat,
        author: Uuid::new_v4(),
        text: text.to_string(),
        attachments: Vec::new(),
    }
}

#[test]
fn rejects_duplicate_ids_and_wrong_api() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    assert!(
        PluginHost::new(vec![
            Box::new(Fake::new(1, Arc::clone(&seen))),
            Box::new(Fake::new(1, Arc::clone(&seen))),
        ])
        .is_err()
    );

    struct WrongApi(PluginManifest);
    impl Plugin for WrongApi {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
    }

    let mut manifest = PluginManifest::new(2, "wrong-api");
    manifest.api = 99;
    assert!(PluginHost::new(vec![Box::new(WrongApi(manifest))]).is_err());
}

#[test]
fn advertises_required_ids_and_reports_misses() {
    struct Required(PluginManifest);
    impl Plugin for Required {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
    }

    let required = PluginManifest::new(7, "required").required(true);
    let host = PluginHost::new(vec![Box::new(Required(required))]).unwrap();

    let adverts = host.adverts();
    assert_eq!(adverts.len(), 1);
    assert_eq!(adverts[0].id, 7);
    assert!(adverts[0].required);
    assert_eq!(host.required(), vec![7]);
    assert_eq!(host.missing_required(&[7]), Vec::<PluginId>::new());
    assert_eq!(host.missing_required(&[]), vec![7]);
}

#[test]
fn moderation_hook_rewrites_and_rejects() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut host = PluginHost::new(vec![Box::new(Fake::new(1, Arc::clone(&seen)))]).unwrap();
    let mut state = crate::server::data::ServerVars::new();
    let mut msg = message(Uuid::new_v4(), "hello");

    let outcome = host.before_accept(
        Uuid::new_v4(),
        ConnectionAccess::FULL,
        &mut state,
        &router(),
        &log(),
        &mut msg,
    );

    assert_eq!(outcome, HookOutcome::Accept);
    assert_eq!(msg.text, "hello [edited]");
    assert_eq!(seen.lock().unwrap().len(), 1);

    struct Rejector(PluginManifest);
    impl Plugin for Rejector {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn on_message_before_accept(
            &mut self,
            _ctx: &mut Context<'_>,
            _message: &mut NewMessage,
        ) -> HookOutcome {
            HookOutcome::Reject {
                reason: "no links".to_string(),
            }
        }
    }

    let manifest = PluginManifest::new(2, "rejector").capability(Capability::MessagesReject);
    let mut host = PluginHost::new(vec![Box::new(Rejector(manifest))]).unwrap();
    let mut msg = message(Uuid::new_v4(), "spam");
    assert_eq!(
        host.before_accept(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            &mut msg,
        ),
        HookOutcome::Reject {
            reason: "no links".to_string()
        }
    );
}

#[test]
fn rejection_without_capability_is_ignored() {
    struct Rejector(PluginManifest);
    impl Plugin for Rejector {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn on_message_before_accept(
            &mut self,
            _ctx: &mut Context<'_>,
            _message: &mut NewMessage,
        ) -> HookOutcome {
            HookOutcome::Reject {
                reason: "nope".to_string(),
            }
        }
    }

    let mut host =
        PluginHost::new(vec![Box::new(Rejector(PluginManifest::new(3, "no-cap")))]).unwrap();
    let mut state = crate::server::data::ServerVars::new();
    let mut msg = message(Uuid::new_v4(), "hello");
    assert_eq!(
        host.before_accept(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            &mut msg,
        ),
        HookOutcome::Accept
    );
}

#[test]
fn capability_gating_hides_operations() {
    struct Probe(PluginManifest);
    impl Plugin for Probe {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn on_plugin_packet(&mut self, ctx: &mut Context<'_>, _payload: &[u8]) -> PluginReply {
            if ctx.files_dir().is_some() {
                PluginReply::Reply(b"allowed".to_vec())
            } else {
                PluginReply::Error("denied".to_string())
            }
        }
    }

    let mut state = crate::server::data::ServerVars::new();
    let mut host = PluginHost::new(vec![Box::new(Probe(PluginManifest::new(
        4,
        "probe-no-cap",
    )))])
    .unwrap();
    assert_eq!(
        host.handle_packet(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            4,
            b"x",
        ),
        PluginDispatch::Error {
            plugin_id: 4,
            reason: "denied".to_string()
        }
    );

    let mut host = PluginHost::new(vec![Box::new(Probe(
        PluginManifest::new(4, "probe-cap").capability(Capability::FilesRead),
    ))])
    .unwrap();
    assert_eq!(
        host.handle_packet(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            4,
            b"x",
        ),
        PluginDispatch::Reply {
            plugin_id: 4,
            payload: b"allowed".to_vec()
        }
    );
}

#[test]
fn routes_packets_and_reports_unknown_and_oversize() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut host = PluginHost::new(vec![Box::new(Fake::new(5, Arc::clone(&seen)))]).unwrap();
    let mut state = crate::server::data::ServerVars::new();

    assert_eq!(
        host.handle_packet(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            99,
            b"x",
        ),
        PluginDispatch::Unknown
    );

    assert_eq!(
        host.handle_packet(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            5,
            b"abc",
        ),
        PluginDispatch::Reply {
            plugin_id: 5,
            payload: b"abc".to_vec()
        }
    );

    let oversize = vec![0u8; crate::protocol::plugin::MAX_PLUGIN_PAYLOAD + 1];
    assert!(matches!(
        host.handle_packet(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            5,
            &oversize,
        ),
        PluginDispatch::Error { plugin_id: 5, .. }
    ));
}

#[test]
fn panicking_plugin_does_not_abort_the_hook() {
    struct Panic(PluginManifest);
    impl Plugin for Panic {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn on_message_before_accept(
            &mut self,
            _ctx: &mut Context<'_>,
            _message: &mut NewMessage,
        ) -> HookOutcome {
            panic!("boom");
        }
    }

    let mut host = PluginHost::new(vec![Box::new(Panic(PluginManifest::new(6, "panic")))]).unwrap();
    let mut state = crate::server::data::ServerVars::new();
    let mut msg = message(Uuid::new_v4(), "hello");
    assert_eq!(
        host.before_accept(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            &mut msg,
        ),
        HookOutcome::Accept
    );
}

#[test]
fn send_message_is_disabled_without_write_capability() {
    struct Caller(PluginManifest);
    impl Plugin for Caller {
        fn manifest(&self) -> &PluginManifest {
            &self.0
        }
        fn on_plugin_packet(&mut self, ctx: &mut Context<'_>, _payload: &[u8]) -> PluginReply {
            let Ok(content) = SizedContent::new(String::new()) else {
                return PluginReply::Error("empty content rejected".to_string());
            };
            match ctx.send_message(
                Uuid::new_v4(),
                Uuid::new_v4(),
                content,
                Vec::new(),
                Vec::new(),
            ) {
                Ok(_) => PluginReply::Reply(b"sent".to_vec()),
                Err(reason) => PluginReply::Error(reason),
            }
        }
    }

    let mut state = crate::server::data::ServerVars::new();
    let mut host =
        PluginHost::new(vec![Box::new(Caller(PluginManifest::new(8, "caller")))]).unwrap();
    assert_eq!(
        host.handle_packet(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            8,
            b"",
        ),
        PluginDispatch::Error {
            plugin_id: 8,
            reason: "missing capability messages.write".to_string()
        }
    );
}

#[test]
fn moderation_hooks_run_in_load_order() {
    struct Ordered {
        manifest: PluginManifest,
        order: u8,
        seen: Arc<Mutex<Vec<u8>>>,
    }

    impl Plugin for Ordered {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }
        fn on_message_before_accept(
            &mut self,
            _ctx: &mut Context<'_>,
            message: &mut NewMessage,
        ) -> HookOutcome {
            self.seen.lock().unwrap().push(self.order);
            message.text.push(char::from(b'0' + self.order));
            HookOutcome::Accept
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut host = PluginHost::new(vec![
        Box::new(Ordered {
            manifest: PluginManifest::new(20, "first"),
            order: 1,
            seen: Arc::clone(&seen),
        }),
        Box::new(Ordered {
            manifest: PluginManifest::new(21, "second"),
            order: 2,
            seen: Arc::clone(&seen),
        }),
    ])
    .unwrap();

    let mut state = crate::server::data::ServerVars::new();
    let mut msg = message(Uuid::new_v4(), "x");
    assert_eq!(
        host.before_accept(
            Uuid::new_v4(),
            ConnectionAccess::FULL,
            &mut state,
            &router(),
            &log(),
            &mut msg,
        ),
        HookOutcome::Accept
    );
    assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
    assert_eq!(msg.text, "x12");
}
