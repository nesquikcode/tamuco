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
}
