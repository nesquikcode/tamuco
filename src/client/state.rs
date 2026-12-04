//! Shared client runtime state. Net workers will update these statuses;
//! the UI already renders them sorted and dimmed.

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ServerStatus {
    #[default]
    Offline,
    Connecting,
    Online,
    Error,
}

impl ServerStatus {
    /// Online first, then connecting, error, and offline at the bottom.
    pub fn sort_rank(self) -> u8 {
        match self {
            ServerStatus::Online => 0,
            ServerStatus::Connecting => 1,
            ServerStatus::Error => 2,
            ServerStatus::Offline => 3,
        }
    }

    pub fn opacity(self) -> f32 {
        match self {
            ServerStatus::Online => 1.0,
            ServerStatus::Connecting => 0.7,
            ServerStatus::Error => 0.6,
            ServerStatus::Offline => 0.45,
        }
    }

    pub fn is_online(self) -> bool {
        self == ServerStatus::Online
    }

    pub fn label(self) -> &'static str {
        match self {
            ServerStatus::Online => "online",
            ServerStatus::Connecting => "connecting",
            ServerStatus::Error => "error",
            ServerStatus::Offline => "offline",
        }
    }
}
