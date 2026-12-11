//! Tests for config defaults, normalization, migration, and JSON round-tripping.

use super::*;

use std::path::{Path, PathBuf};

#[test]
fn hex_key_roundtrip() {
    let key = [0xab; 32];
    let encoded = hex_32(key);
    assert_eq!(parse_hex_32(&encoded).unwrap(), key);
    assert_eq!(parse_hex_32(&format!("0x{encoded}")).unwrap(), key);
}

#[test]
fn theme_name_is_sanitized() {
    assert_eq!(sanitize_file_stem("dark.json"), "dark");
    assert_eq!(sanitize_file_stem("../evil"), "___evil");
    assert_eq!(sanitize_file_stem(""), "default");
}

#[test]
fn avatar_path_resolves_against_the_config_directory() {
    let mut config = ClientConfig::default();
    config.path = Some(PathBuf::from("conf/tamuco-client.json"));
    config.profile.avatar = Some(PathBuf::from("images/me.png"));
    config.normalize();

    let avatar = config.profile.avatar.expect("relative avatar must be kept");
    assert!(avatar.is_absolute());
    assert!(avatar.ends_with(Path::new("conf").join("images").join("me.png")));

    config.profile.avatar = Some(PathBuf::from("   "));
    config.normalize();
    assert!(config.profile.avatar.is_none());
}

#[test]
fn legacy_top_level_profile_fields_are_migrated() {
    let mut config: ClientConfig = serde_json::from_str(
        r#"{
            "nickname": "Old name",
            "avatar": "images/old.png",
            "servers": [{"name": "s", "host": "127.0.0.1", "port": 1}]
        }"#,
    )
    .expect("old config must deserialize");

    config.normalize();
    assert_eq!(config.profile.nickname.as_deref(), Some("Old name"));
    assert!(config.profile.avatar.is_some());

    let encoded = serde_json::to_string(&config).unwrap();
    let value: serde_json::Value = serde_json::from_str(&encoded).unwrap();
    assert!(value.get("nickname").is_none(), "{encoded}");
    assert!(value.get("avatar").is_none(), "{encoded}");
    assert_eq!(
        value["profile"]["nickname"].as_str(),
        Some("Old name"),
        "{encoded}"
    );
}

#[test]
fn server_profile_overrides_the_shared_profile_field_by_field() {
    let mut config = ClientConfig::default();
    config.profile.nickname = Some("shared".to_string());
    config.profile.avatar = Some(PathBuf::from("shared.png"));
    config.servers.push(ServerConfig {
        username: Some("handle".to_string()),
        profile: Some(ProfileConfig {
            nickname: Some("local".to_string()),
            avatar: None,
        }),
        ..ServerConfig::default()
    });
    config.normalize();

    let profile = config.profile_for(0);
    assert_eq!(profile.nickname.as_deref(), Some("local"));
    assert!(profile.avatar.is_some());
    assert_eq!(config.username_for(0).as_deref(), Some("handle"));
}

#[test]
fn invalid_server_username_is_dropped_with_a_warning() {
    let mut config = ClientConfig::default();
    config.servers.push(ServerConfig {
        username: Some("bad name".to_string()),
        ..ServerConfig::default()
    });
    config.normalize();

    assert!(config.servers[0].username.is_none());
    assert!(
        config
            .warnings
            .iter()
            .any(|warning| warning.contains("invalid username")),
        "{:?}",
        config.warnings
    );
}

#[test]
fn defaults_are_normalized() {
    let mut config = ClientConfig::default();
    config.window.width_percent = 1000.0;
    config.layout.chat_list_ratio = 5.0;
    config.layout.message_width_ratio = 5.0;
    config.servers.push(ServerConfig::default());
    config.normalize();

    assert_eq!(config.window.width_percent, 100.0);
    assert_eq!(config.layout.chat_list_ratio, 0.60);
    assert_eq!(config.layout.message_width_ratio, 1.0);
    assert!(config.servers[0].client_uuid.is_some());
}

#[test]
fn auto_download_defaults_to_ten_mebibytes() {
    let config = ClientConfig::default();
    assert_eq!(config.memory.auto_download_max_mb, 10);
    assert_eq!(config.memory.auto_download_limit(), 10 * 1024 * 1024);
    assert_eq!(config.updates.channel, UpdateChannel::Stable);
}

#[test]
fn auto_download_limit_is_clamped() {
    let mut config = ClientConfig::default();
    config.memory.auto_download_max_mb = 10_000;
    config.normalize();
    assert_eq!(config.memory.auto_download_max_mb, MAX_AUTO_DOWNLOAD_MAX_MB);

    config.memory.auto_download_max_mb = 0;
    config.normalize();
    assert_eq!(config.memory.auto_download_limit(), 0);
}

#[test]
fn old_configs_without_memory_and_updates_get_defaults() {
    let config: ClientConfig =
        serde_json::from_str(r#"{"appearance": {"ui_scale": 1.0}, "servers": []}"#)
            .expect("old config must deserialize");
    assert_eq!(config.memory.auto_download_max_mb, 10);
    assert_eq!(config.updates.channel, UpdateChannel::Stable);
}

#[test]
fn last_server_roundtrips_and_resolves_by_address() {
    let mut config = ClientConfig::default();
    config.servers.push(ServerConfig {
        host: "one.example".to_string(),
        port: 8080,
        ..ServerConfig::default()
    });
    config.servers.push(ServerConfig {
        host: "two.example".to_string(),
        port: 9000,
        ..ServerConfig::default()
    });

    assert_eq!(config.last_server_index(), None);
    config.last_server = Some("two.example:9000".to_string());
    assert_eq!(config.last_server_index(), Some(1));

    let encoded = serde_json::to_string(&config).unwrap();
    let decoded: ClientConfig = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.last_server.as_deref(), Some("two.example:9000"));
    assert_eq!(decoded.last_server_index(), Some(1));

    // A server that is gone (or whose host changed) falls back to the first.
    let mut removed = decoded;
    removed.servers.truncate(1);
    assert_eq!(removed.last_server_index(), None);
}

#[test]
fn update_channel_roundtrips_through_json() {
    let mut config = ClientConfig::default();
    config.updates.channel = UpdateChannel::Dev;
    let encoded = serde_json::to_string(&config).unwrap();
    let decoded: ClientConfig = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded.updates.channel, UpdateChannel::Dev);
    assert!(encoded.contains("\"dev\""));
}

#[test]
fn notifications_are_enabled_by_default() {
    let config = ClientConfig::default();
    let chat = Uuid::new_v4();
    assert!(config.notifications.enabled);
    assert!(config.notifications.chat_enabled("one.example:8080", chat));
    assert!(
        config
            .notifications
            .user_enabled("one.example:8080", chat, "Alice")
    );
}

#[test]
fn notification_settings_are_keyed_per_server_chat_and_author() {
    let mut settings = NotificationsConfig::default();
    let chat = Uuid::new_v4();
    let other = Uuid::new_v4();

    settings.set_chat_enabled("one.example:8080", chat, false);
    assert!(!settings.chat_enabled("one.example:8080", chat));
    // The same chat UUID on another server keeps its own setting.
    assert!(settings.chat_enabled("two.example:9000", chat));
    assert!(settings.chat_enabled("one.example:8080", other));
    // Re-enable the chat before testing per-user silencing.
    settings.set_chat_enabled("one.example:8080", chat, true);
    assert!(settings.chat_enabled("one.example:8080", chat));

    settings.set_user_enabled("one.example:8080", chat, "Alice", false);
    assert!(!settings.user_enabled("one.example:8080", chat, "Alice"));
    assert!(settings.user_enabled("one.example:8080", chat, "Bob"));
    // A silenced user is local only: the chat stays enabled.
    assert!(settings.chat_enabled("one.example:8080", chat));

    settings.set_user_enabled("one.example:8080", chat, "Alice", true);
    assert!(settings.user_enabled("one.example:8080", chat, "Alice"));

    // The master switch overrides both levels but keeps their stored state.
    settings.enabled = false;
    assert!(!settings.chat_enabled("one.example:8080", chat));
    assert!(!settings.user_enabled("one.example:8080", chat, "Bob"));
}

#[test]
fn notification_settings_roundtrip_through_json() {
    let mut config = ClientConfig::default();
    let chat = Uuid::new_v4();
    config.notifications.enabled = false;
    config
        .notifications
        .set_chat_enabled("one.example:8080", chat, false);
    config
        .notifications
        .set_user_enabled("one.example:8080", chat, "Alice", false);

    let encoded = serde_json::to_string(&config).unwrap();
    let decoded: ClientConfig = serde_json::from_str(&encoded).unwrap();
    assert!(!decoded.notifications.enabled);
    assert!(!decoded.notifications.chat_enabled("one.example:8080", chat));
    assert!(
        !decoded
            .notifications
            .user_enabled("one.example:8080", chat, "Alice")
    );
    // Unknown or old configs simply keep the defaults.
    let legacy: ClientConfig = serde_json::from_str("{}").unwrap();
    assert!(legacy.notifications.enabled);
}
