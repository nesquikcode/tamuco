//! Server plugin API.
//!
//! A plugin is a `Send` value registered in a [`PluginHost`]. The core calls
//! its hooks with a [`Context`] that contains the shared server state, the
//! router and the plugin's capability list; the plugin never owns state,
//! sockets or the router directly.
//!
//! The API is loader-agnostic: nothing here assumes how a plugin module was
//! obtained. A dynamic library loader, a built-in list or a test harness all
//! produce `Vec<Box<dyn Plugin>>` and call [`PluginHost::new`].
//!
//! See `docs/PLUGINS.md` for the wire negotiation and the three plugin kinds.

mod context;
mod host;
#[cfg(feature = "plugin-loader")]
mod loader;
#[cfg(test)]
mod tests;

pub use crate::protocol::plugin::{Capability, PluginManifest};
pub use context::Context;
pub use host::{HookOutcome, NewMessage, Plugin, PluginDispatch, PluginHost, PluginReply};
#[cfg(feature = "plugin-loader")]
pub use loader::{load_host, load_plugins};
