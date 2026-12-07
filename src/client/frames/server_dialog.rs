//! In-window modal for adding a server to the config.
//!
//! The dialog is rendered by `MainView` on top of the normal shell while
//! [`ServerDialogDraft`] is present. It edits plain state; the actual config
//! mutation and connection start happen in `MainView::submit_server_dialog`.
//!
//! The child modules hold the draft state and address parsing, the small
//! controls, and the overlay render pass; this root re-exports the public API.

mod draft;
mod render;
mod widgets;

pub use draft::{DialogField, ServerDialogDraft, parse_host_port};
pub use render::overlay;
