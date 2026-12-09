//! Stable C ABI for dynamically loaded Tamuco plugins.
//!
//! A plugin is a `cdylib` that exports [`ENTRY_SYMBOL`] and returns a pointer
//! to a [`PluginVTable`]. The host copies the vtable, creates one opaque
//! handle, and talks to the plugin exclusively through postcard-encoded blobs.
//!
//! # Additive-only rules
//!
//! - The vtable carries [`ABI_VERSION`] and its own `size`. A host refuses a
//!   plugin with a different version or a smaller vtable and never guesses.
//! - New vtable fields are appended; existing offsets and meanings never
//!   change. The host reads only the prefix it was compiled against.
//! - New operations get a new [`op`] number. Unknown operations return
//!   [`error::UNKNOWN_OP`] instead of panicking.
//! - New payload fields are appended with serde defaults; enum variants are
//!   only appended, never reordered or removed.
//! - No Rust trait objects, `String`, `Vec` or references cross the C
//!   boundary. Only integers, function pointers, opaque handle pointers and
//!   byte buffers do. Strings and collections live inside postcard blobs.
//! - Unknown capability strings are refused by the host when the manifest is
//!   read; the plugin is skipped with a log line.
//! - A plugin panic must not unwind into the host. The exported shim wraps
//!   every operation and the destructor in [`std::panic::catch_unwind`] and
//!   returns [`error::PANIC`] instead.
//!
//! # Buffer protocol
//!
//! [`PluginVTable::call`] takes an input blob and an output buffer:
//!
//! 1. The host serializes the request with postcard and calls with
//!    `output = null`, `output_cap = 0`.
//! 2. The plugin serializes its answer and returns the full byte length. It
//!    writes nothing when the answer does not fit.
//! 3. The host rejects lengths above [`MAX_BLOB`], allocates that many bytes
//!    and calls again with the real buffer. The returned length is the number
//!    of valid bytes.
//! 4. A negative return value is an [`error`] code. Inputs and outputs are
//!    hard-capped at [`MAX_BLOB`] to bound a broken plugin's allocation.
//!
//! # Writing a plugin
//!
//! Implement [`PluginImpl`] (safe Rust methods only) and call
//! [`export_plugin!`]. The macro builds the vtable, catches panics, and exports
//! the entry symbol. See `crates/tamuco-plugin-example`.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

use serde::Serialize;
use serde::de::DeserializeOwned;

mod types;

pub use types::{
    ChatInfo, Command, DraftDecision, DraftMessage, Manifest, ManifestError, PluginId, PluginReply,
    PluginUuid, ServerEvent, SettingsRow, SettingsSection, StoredMessage,
};

/// Version of the vtable and operation contract implemented by this crate.
pub const ABI_VERSION: u16 = 1;

/// Symbol every plugin library must export.
///
/// The symbol is a function with the signature
/// `unsafe extern "C" fn() -> *const PluginVTable`.
pub const ENTRY_SYMBOL: &str = "tamuco_plugin_v1";

/// Hard cap for one postcard request or response.
pub const MAX_BLOB: usize = 64 * 1024;

/// Operation numbers understood by the shim. New operations are appended.
pub mod op {
    /// No request; returns [`super::Manifest`].
    pub const MANIFEST: u32 = 0;
    /// No request; returns `Vec<Command>`.
    pub const STARTUP: u32 = 1;
    /// No request; returns `()`.
    pub const SHUTDOWN: u32 = 2;
    /// [`super::ServerEvent`] in, `Vec<Command>` out.
    pub const SERVER_EVENT: u32 = 3;
    /// No request; returns `Vec<SettingsSection>`.
    pub const SETTINGS: u32 = 4;
    /// [`super::DraftMessage`] in, [`super::DraftDecision`] out.
    pub const BEFORE_ACCEPT: u32 = 5;
    /// [`super::StoredMessage`] in, `()` out.
    pub const AFTER_ACCEPT: u32 = 6;
    /// [`super::ChatInfo`] in, `()` out.
    pub const CHAT_CREATED: u32 = 7;
    /// `Vec<u8>` payload in, [`super::PluginReply`] out.
    pub const PLUGIN_PACKET: u32 = 8;
}

/// Negative return codes from [`PluginVTable::call`].
pub mod error {
    /// The operation number is unknown to this plugin.
    pub const UNKNOWN_OP: isize = -1;
    /// The request blob is not valid postcard for the operation.
    pub const BAD_INPUT: isize = -2;
    /// The plugin could not encode its answer.
    pub const BAD_OUTPUT: isize = -3;
    /// The request exceeds [`super::MAX_BLOB`].
    pub const INPUT_TOO_LARGE: isize = -4;
    /// The answer exceeds [`super::MAX_BLOB`].
    pub const OUTPUT_TOO_LARGE: isize = -5;
    /// The handle is null or was already destroyed.
    pub const BAD_HANDLE: isize = -6;
    /// The plugin panicked; the host catches it and disables the operation.
    pub const PANIC: isize = -7;
}

/// Opaque plugin instance pointer owned by the host.
pub type Handle = *mut c_void;

/// Creates one plugin instance.
pub type PluginCreate = unsafe extern "C" fn() -> Handle;

/// Destroys one plugin instance. Must tolerate a null handle.
pub type PluginDestroy = unsafe extern "C" fn(Handle);

/// One plugin call over postcard blobs. See the buffer protocol above.
pub type PluginCall = unsafe extern "C" fn(Handle, u32, *const u8, usize, *mut u8, usize) -> isize;

/// The C vtable returned by [`ENTRY_SYMBOL`].
///
/// Field order is frozen for [`ABI_VERSION`] 1. New fields belong at the end;
/// the `size` field lets a host reject an older, shorter vtable and makes it
/// safe to ignore appended fields.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct PluginVTable {
    /// [`ABI_VERSION`] the plugin was built against.
    pub abi_version: u16,
    /// Reserved for alignment; always zero in v1.
    pub _reserved: u16,
    /// Size of this struct in bytes, as compiled into the plugin.
    pub size: u32,
    pub create: PluginCreate,
    pub destroy: PluginDestroy,
    pub call: PluginCall,
}

impl std::fmt::Debug for PluginVTable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PluginVTable")
            .field("abi_version", &self.abi_version)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// What went wrong while talking to a plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AbiError {
    /// The entry symbol returned a null vtable pointer.
    NullVtable,
    /// The plugin was built against another ABI version.
    AbiMismatch { plugin: u16, host: u16 },
    /// The vtable is smaller than the prefix this host understands.
    VtableTooSmall { plugin: u32, host: u32 },
    /// The plugin returned one of the negative [`error`] codes.
    Status(isize),
    /// A blob would exceed [`MAX_BLOB`].
    TooLarge { len: usize },
    /// The plugin changed its answer length between the probe and the call.
    UnstableLength { first: usize, second: usize },
    /// Local postcard encoding failed.
    Encode(String),
    /// The plugin answer was not valid postcard.
    Decode(String),
}

impl std::fmt::Display for AbiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AbiError::NullVtable => write!(formatter, "plugin returned a null vtable"),
            AbiError::AbiMismatch { plugin, host } => {
                write!(formatter, "plugin abi {plugin}, host abi {host}")
            }
            AbiError::VtableTooSmall { plugin, host } => {
                write!(
                    formatter,
                    "plugin vtable is {plugin} bytes, host needs {host}"
                )
            }
            AbiError::Status(code) => write!(formatter, "plugin call failed with code {code}"),
            AbiError::TooLarge { len } => {
                write!(formatter, "plugin blob is {len} bytes (maximum {MAX_BLOB})")
            }
            AbiError::UnstableLength { first, second } => {
                write!(
                    formatter,
                    "plugin answer length changed from {first} to {second}"
                )
            }
            AbiError::Encode(error) => write!(formatter, "failed to encode request: {error}"),
            AbiError::Decode(error) => write!(formatter, "failed to decode answer: {error}"),
        }
    }
}

impl std::error::Error for AbiError {}

/// Validates the version and size prefix of one vtable pointer.
///
/// # Safety
///
/// `table` must point to a live [`PluginVTable`] whose library is still loaded.
pub unsafe fn validate_vtable(table: *const PluginVTable) -> Result<(), AbiError> {
    if table.is_null() {
        return Err(AbiError::NullVtable);
    }
    // SAFETY: the caller guarantees that the pointer is valid.
    let table = unsafe { &*table };
    if table.abi_version != ABI_VERSION {
        return Err(AbiError::AbiMismatch {
            plugin: table.abi_version,
            host: ABI_VERSION,
        });
    }
    let required = std::mem::size_of::<PluginVTable>() as u32;
    if table.size < required {
        return Err(AbiError::VtableTooSmall {
            plugin: table.size,
            host: required,
        });
    }
    Ok(())
}

/// Builds the vtable for `T`. Used by [`export_plugin!`] and by tests that
/// need a native shim without a dynamic library.
pub const fn vtable_for<T: PluginImpl + Default>() -> PluginVTable {
    PluginVTable {
        abi_version: ABI_VERSION,
        _reserved: 0,
        size: std::mem::size_of::<PluginVTable>() as u32,
        create: create_impl::<T>,
        destroy: destroy_impl::<T>,
        call: call_impl::<T>,
    }
}

/// Calls one operation and returns its decoded answer.
///
/// The input is serialized locally and the answer is decoded from the plugin's
/// blob. See the buffer protocol at the crate root.
///
/// # Safety
///
/// `handle` must belong to `table` and both must stay valid for the whole
/// call. The host serializes access to one plugin instance.
pub unsafe fn invoke<In, Out>(
    table: &PluginVTable,
    handle: Handle,
    operation: u32,
    input: &In,
) -> Result<Out, AbiError>
where
    In: Serialize + ?Sized,
    Out: DeserializeOwned,
{
    let input =
        postcard::to_allocvec(input).map_err(|error| AbiError::Encode(error.to_string()))?;
    if input.len() > MAX_BLOB {
        return Err(AbiError::TooLarge { len: input.len() });
    }

    // Probe with no output buffer: the plugin reports the full answer length.
    // SAFETY: the caller guarantees the vtable and handle are live.
    let needed = unsafe {
        (table.call)(
            handle,
            operation,
            input.as_ptr(),
            input.len(),
            ptr::null_mut(),
            0,
        )
    };
    if needed < 0 {
        return Err(AbiError::Status(needed));
    }
    let mut capacity = needed as usize;
    if capacity > MAX_BLOB {
        return Err(AbiError::TooLarge { len: capacity });
    }

    // A plugin may report a different length on the real call; retry once with
    // the corrected size instead of trusting a buffer the plugin did not fill.
    for _ in 0..2 {
        let mut output = vec![0u8; capacity];
        // SAFETY: same contract as the probe; `output` has `capacity` bytes.
        let written = unsafe {
            (table.call)(
                handle,
                operation,
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
                output.len(),
            )
        };
        if written < 0 {
            return Err(AbiError::Status(written));
        }
        let written = written as usize;
        if written > MAX_BLOB {
            return Err(AbiError::TooLarge { len: written });
        }
        if written == capacity {
            return postcard::from_bytes(&output)
                .map_err(|error| AbiError::Decode(error.to_string()));
        }
        if written > capacity {
            return Err(AbiError::UnstableLength {
                first: capacity,
                second: written,
            });
        }
        capacity = written;
    }

    Err(AbiError::UnstableLength {
        first: needed as usize,
        second: capacity,
    })
}

/// Safe Rust surface a plugin implements. The macro turns this into the C
/// vtable; no method is ever called across the boundary directly.
///
/// `Default` is required because the host creates an instance before any hook
/// runs. Keep constructors cheap and side-effect free.
pub trait PluginImpl: Send + 'static {
    /// Trust declaration. Read once at load time, before any hook.
    fn manifest(&self) -> Manifest;

    /// Called once after load. Unused on the server side.
    fn on_startup(&mut self) -> Vec<Command> {
        Vec::new()
    }

    /// Called once when the host unloads the plugin.
    fn on_shutdown(&mut self) {}

    /// A server plugin packet delivered to a `both` client plugin.
    fn on_server_event(&mut self, _event: &ServerEvent) -> Vec<Command> {
        Vec::new()
    }

    /// Declarative settings blocks. The host only asks plugins holding
    /// `ui.settings`.
    fn settings_sections(&self) -> Vec<SettingsSection> {
        Vec::new()
    }

    /// Moderation/automation seam. The host applies a rewrite only with
    /// `messages.write` and a rejection only with `messages.reject`.
    fn on_message_before_accept(&mut self, _message: &mut DraftMessage) -> DraftDecision {
        DraftDecision::accept()
    }

    /// Notification after a message was stored and ordered.
    fn on_message_after_accept(&mut self, _message: &StoredMessage) {}

    /// Notification after a chat was created.
    fn on_chat_created(&mut self, _chat: &ChatInfo) {}

    /// A `Client::Plugin` payload addressed to this plugin.
    fn on_plugin_packet(&mut self, _payload: &[u8]) -> PluginReply {
        PluginReply::None
    }
}

/// Exports a [`PluginImpl`] as a plugin library.
///
/// The type must implement [`Default`]; keep the default constructor free of
/// side effects because it runs before `on_startup`.
///
/// ```ignore
/// tamuco_plugin_sdk::export_plugin!(MyPlugin);
/// ```
#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        const _: () = {
            static TAMUCO_PLUGIN_VTABLE: $crate::PluginVTable = $crate::vtable_for::<$plugin>();

            #[unsafe(no_mangle)]
            pub extern "C" fn tamuco_plugin_v1() -> *const $crate::PluginVTable {
                &TAMUCO_PLUGIN_VTABLE
            }
        };
    };
}

extern "C" fn create_impl<T: PluginImpl + Default>() -> Handle {
    catch_unwind(AssertUnwindSafe(|| {
        Box::into_raw(Box::<T>::default()) as Handle
    }))
    .unwrap_or(ptr::null_mut())
}

unsafe extern "C" fn destroy_impl<T: PluginImpl>(handle: Handle) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !handle.is_null() {
            // SAFETY: `handle` was created by `create_impl::<T>`.
            drop(unsafe { Box::from_raw(handle as *mut T) });
        }
    }));
}

unsafe extern "C" fn call_impl<T: PluginImpl>(
    handle: Handle,
    operation: u32,
    input: *const u8,
    input_len: usize,
    output: *mut u8,
    output_cap: usize,
) -> isize {
    catch_unwind(AssertUnwindSafe(|| {
        dispatch::<T>(handle, operation, input, input_len, output, output_cap)
    }))
    .unwrap_or(error::PANIC)
}

fn dispatch<T: PluginImpl>(
    handle: Handle,
    operation: u32,
    input: *const u8,
    input_len: usize,
    output: *mut u8,
    output_cap: usize,
) -> isize {
    if handle.is_null() {
        return error::BAD_HANDLE;
    }
    if input_len > MAX_BLOB {
        return error::INPUT_TOO_LARGE;
    }
    let input: &[u8] = if input_len == 0 {
        &[]
    } else if input.is_null() {
        return error::BAD_INPUT;
    } else {
        // SAFETY: the host passes `input_len` readable bytes.
        unsafe { std::slice::from_raw_parts(input, input_len) }
    };
    // SAFETY: the handle was created by `create_impl::<T>` and calls are
    // serialized by the host.
    let plugin = unsafe { &mut *(handle as *mut T) };

    match operation {
        op::MANIFEST => encode(&plugin.manifest(), output, output_cap),
        op::STARTUP => encode(&plugin.on_startup(), output, output_cap),
        op::SHUTDOWN => encode(&plugin.on_shutdown(), output, output_cap),
        op::SERVER_EVENT => match decode::<ServerEvent>(input) {
            Ok(event) => encode(&plugin.on_server_event(&event), output, output_cap),
            Err(code) => code,
        },
        op::SETTINGS => encode(&plugin.settings_sections(), output, output_cap),
        op::BEFORE_ACCEPT => match decode::<DraftMessage>(input) {
            Ok(mut message) => {
                let decision = plugin.on_message_before_accept(&mut message);
                encode(&decision, output, output_cap)
            }
            Err(code) => code,
        },
        op::AFTER_ACCEPT => match decode::<StoredMessage>(input) {
            Ok(message) => encode(
                &plugin.on_message_after_accept(&message),
                output,
                output_cap,
            ),
            Err(code) => code,
        },
        op::CHAT_CREATED => match decode::<ChatInfo>(input) {
            Ok(chat) => encode(&plugin.on_chat_created(&chat), output, output_cap),
            Err(code) => code,
        },
        op::PLUGIN_PACKET => match decode::<Vec<u8>>(input) {
            Ok(payload) => encode(&plugin.on_plugin_packet(&payload), output, output_cap),
            Err(code) => code,
        },
        _ => error::UNKNOWN_OP,
    }
}

fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, isize> {
    postcard::from_bytes(bytes).map_err(|_| error::BAD_INPUT)
}

fn encode<T: Serialize + ?Sized>(value: &T, output: *mut u8, output_cap: usize) -> isize {
    let bytes = match postcard::to_allocvec(value) {
        Ok(bytes) => bytes,
        Err(_) => return error::BAD_OUTPUT,
    };
    if bytes.len() > MAX_BLOB {
        return error::OUTPUT_TOO_LARGE;
    }
    if bytes.len() > output_cap {
        return bytes.len() as isize;
    }
    if !bytes.is_empty() {
        if output.is_null() {
            return error::BAD_OUTPUT;
        }
        // SAFETY: the host guarantees `output` has `output_cap` writable bytes
        // and `bytes.len() <= output_cap`.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), output, bytes.len());
        }
    }
    bytes.len() as isize
}

#[cfg(test)]
mod tests;
