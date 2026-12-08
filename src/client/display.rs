//! Display helpers for names the server could not resolve.
//!
//! Users may have neither a nickname nor a username. In that case the last
//! eight characters of the UUID that came with the message are shown: the real
//! UUID for the author's own client and the virtual UUID for everyone else.
//! The server already sends the correct form per viewer, so the client only has
//! to shorten it.

use uuid::Uuid;

/// Last eight characters of the UUID's simple (unhyphenated) form.
pub fn short_uuid(uuid: Uuid) -> String {
    let simple = uuid.simple().to_string();
    simple[simple.len() - 8..].to_string()
}

/// Resolves a user-visible name: nickname/username first, UUID tail otherwise.
pub fn user_name(name: Option<&str>, uuid: Uuid) -> String {
    name.map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| short_uuid(uuid))
}

/// Human-readable byte count with a one-decimal fraction. The UI is Russian,
/// so the suffixes are too.
pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.1} ГБ", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} МБ", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} КБ", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} Б")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_names_fall_back_to_the_last_eight_uuid_chars() {
        let uuid = Uuid::parse_str("b17ac706-5dd7-4c09-abb7-7a8cbbce9491").unwrap();
        assert_eq!(short_uuid(uuid), "bbce9491");
        assert_eq!(user_name(None, uuid), "bbce9491");
        assert_eq!(user_name(Some("   "), uuid), "bbce9491");
        assert_eq!(user_name(Some("nick"), uuid), "nick");
    }

    #[test]
    fn sizes_switch_units() {
        assert_eq!(format_size(0), "0 Б");
        assert_eq!(format_size(1023), "1023 Б");
        assert_eq!(format_size(1024), "1.0 КБ");
        assert_eq!(format_size(1024 * 1024), "1.0 МБ");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0 ГБ");
    }
}
