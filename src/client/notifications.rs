//! OS notifications for incoming chat messages.
//!
//! Network workers cannot touch GPUI, so a new message only queues a
//! [`PendingNotification`] here. `MainView::render` drains the queue, applies
//! the local [`NotificationsConfig`](crate::client::config::NotificationsConfig)
//! filters and asks the platform to post the notification.
//!
//! The notification tag is the `tamuco://chat/<uuid>` deep link, which keeps
//! tap routing identical on every platform: the platform handler queues the
//! tag as a link and the next frame opens it through the normal
//! [`TamucoLink`](crate::client::links::TamucoLink) path.
//!
//! Desktop uses GPUI's system-notification API (`gpui-pre-windows` implements
//! it with WinRT toasts). Android uses the `gpui-mobile` notifications package
//! and its Java helper, which builds the tap intent from the same payload.

use std::sync::Mutex;

use gpui::App;
use uuid::Uuid;

use crate::client::config::NotificationsConfig;
use crate::protocol::chat::{Attachments, ClientMessage};

/// Cap on queued notifications. The UI drains on the next frame, so this only
/// matters for a burst that lands while the app is busy or suspended.
const QUEUE_LIMIT: usize = 16;

/// AppUserModelID registered for Windows toasts. Keep it stable so the
/// Start-menu entry created on first use keeps matching.
#[cfg(not(target_os = "android"))]
const APP_IDENTITY: (&str, &str) = ("dev.tamuco.client", "Tamuco");

/// One incoming message noticed by a network worker.
#[derive(Debug, Clone)]
pub struct PendingNotification {
    /// Server address (`host:port`), used to key the local settings.
    pub server_address: String,
    /// Server name shown in the notification.
    pub server_name: String,
    pub chat: Uuid,
    /// Chat name shown in the notification title.
    pub chat_name: String,
    /// Author display name; also the per-user settings key within the chat.
    pub author: String,
    /// One-line message preview.
    pub preview: String,
    /// `tamuco://chat/<uuid>` opened when the notification is tapped.
    pub link: String,
}

static QUEUE: Mutex<Vec<PendingNotification>> = Mutex::new(Vec::new());
static LINKS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Latest local notification settings, mirrored for network workers. They
/// cannot reach the GPUI global, but Android has to post a background message
/// without waiting for a frame.
static SETTINGS: Mutex<Option<NotificationsConfig>> = Mutex::new(None);

/// Keeps the worker-side filter in sync with the saved configuration. Called
/// from bootstrap and after every settings change.
pub fn set_settings(settings: NotificationsConfig) {
    *SETTINGS.lock().unwrap() = Some(settings);
}

/// Queues one notification for the next UI frame.
///
/// Filtering happens here as well as in the UI so an Android message that
/// arrives while the app is in the background still respects the settings.
/// The UI re-checks the live config before posting.
pub fn queue(notification: PendingNotification) {
    let Some(settings) = SETTINGS.lock().unwrap().clone() else {
        return;
    };
    if !settings.user_enabled(
        &notification.server_address,
        notification.chat,
        &notification.author,
    ) {
        return;
    }

    // Android stops drawing frames while the Activity is paused, so the UI
    // would not drain the queue until the user came back. Post right here on
    // the network thread instead; the notification id still deduplicates per
    // chat. The currently open chat is only suppressed while the app is
    // foreground, which the UI still handles.
    #[cfg(target_os = "android")]
    if !app_active() {
        show_android(&notification);
        return;
    }

    let mut queue = QUEUE.lock().unwrap();
    if queue.len() >= QUEUE_LIMIT {
        queue.remove(0);
    }
    queue.push(notification);
}

/// Whether the Android Activity is currently resumed. A paused app draws no
/// frames, so background messages must be posted from the worker directly.
#[cfg(target_os = "android")]
fn app_active() -> bool {
    gpui_mobile::android::jni::platform().is_some_and(|platform| platform.is_active())
}

/// Drains the queued notifications.
pub fn take() -> Vec<PendingNotification> {
    std::mem::take(&mut *QUEUE.lock().unwrap())
}

/// Queues a notification tag (or Android deep link) to open on the next frame.
pub fn queue_link(link: String) {
    LINKS.lock().unwrap().push(link);
}

/// Drains links delivered by a notification tap or an external deep link.
pub fn take_links() -> Vec<String> {
    std::mem::take(&mut *LINKS.lock().unwrap())
}

/// Registers the platform notification identity and channel. Called once from
/// the client bootstrap; a failure only means no notification will be shown.
pub fn initialize(cx: &mut App) {
    #[cfg(target_os = "android")]
    {
        let _ = cx;
        let _ = gpui_mobile::packages::notifications::initialize();
        // Android 13+ requires a runtime grant before anything is posted.
        // The request blocks until the user answers the system dialog, so it
        // must not run on the native thread that is still setting up the app.
        use gpui_mobile::packages::permission_handler::{self, Permission};
        let granted = permission_handler::check_permission(Permission::Notification)
            .is_ok_and(|status| status.is_granted());
        if !granted {
            std::thread::spawn(|| {
                let _ = permission_handler::request_permission(Permission::Notification);
            });
        }
    }
    #[cfg(not(target_os = "android"))]
    {
        cx.set_app_identity(APP_IDENTITY.0, APP_IDENTITY.1);
        // Notification taps arrive as tags; hand them to the UI queue so the
        // next frame can route them like any other `tamuco://` link.
        cx.on_system_notification_response(|response, _cx| {
            queue_link(response.tag.to_string());
        });
    }
}

/// Posts one notification through the platform API.
pub fn show(cx: &mut App, notification: &PendingNotification) {
    #[cfg(target_os = "android")]
    {
        let _ = cx;
        show_android(notification);
    }
    #[cfg(not(target_os = "android"))]
    {
        let title = format!("{} · {}", notification.chat_name, notification.server_name);
        let body = format!("{}: {}", notification.author, notification.preview);
        cx.show_system_notification(gpui::SystemNotification {
            tag: notification.link.clone().into(),
            title: title.into(),
            body: body.into(),
            actions: Vec::new(),
        });
    }
}

/// Android posting path. Safe to call from any thread: the `gpui-mobile`
/// helper only goes through JNI and the system `NotificationManager`.
#[cfg(target_os = "android")]
fn show_android(notification: &PendingNotification) {
    use gpui_mobile::packages::notifications::{
        self, Importance, Notification, NotificationChannel,
    };
    let channel = NotificationChannel {
        id: "messages".to_string(),
        name: "Сообщения".to_string(),
        description: "Новые сообщения в чатах".to_string(),
        importance: Importance::High,
    };
    let notification = Notification {
        // One id per chat: a newer message replaces the previous banner
        // instead of stacking messages from the same conversation.
        id: chat_notification_id(notification.chat),
        title: format!("{} · {}", notification.chat_name, notification.server_name),
        body: format!("{}: {}", notification.author, notification.preview),
        channel,
        payload: Some(notification.link.clone()),
    };
    let _ = notifications::show(&notification);
}

/// Stable positive notification id for a chat.
#[cfg(target_os = "android")]
fn chat_notification_id(chat: Uuid) -> i32 {
    let id = (chat.as_u128() & 0x7fff_ffff) as i32;
    if id == 0 { 1 } else { id }
}

/// One-line preview of a message: its text with whitespace collapsed, or the
/// attachment kind when there is no text. Shared with the chat-list subtitle so
/// both places describe a message the same way.
pub(crate) fn message_preview(message: &ClientMessage) -> String {
    let text = message.content.text.trim();
    if !text.is_empty() {
        return text.split_whitespace().collect::<Vec<_>>().join(" ");
    }

    match message.attachments.first() {
        Some(Attachments::Photo { .. })
        | Some(Attachments::PhotoUrl { .. })
        | Some(Attachments::PhotoFile { .. }) => "Фотография".to_string(),
        Some(Attachments::Video { .. }) => "Видео".to_string(),
        Some(Attachments::Audio { name, .. }) if !name.trim().is_empty() => name.clone(),
        Some(Attachments::Audio { .. }) => "Аудио".to_string(),
        Some(Attachments::File { name, .. }) if !name.trim().is_empty() => name.clone(),
        Some(Attachments::File { .. }) => "Файл".to_string(),
        None => "Сообщение".to_string(),
    }
}
