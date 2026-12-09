//! Low-level dynamic library discovery shared by the client and server loaders.
//!
//! The loader scans a directory for native libraries, resolves the documented
//! entry symbol, checks the ABI prefix and creates one plugin handle. A missing
//! directory, an empty directory or one broken library is reported and skipped;
//! it never aborts host startup.
//!
//! The [`NativePlugin`] wrapper keeps the [`libloading::Library`] alive for as
//! long as its handle exists, so the plugin is never unloaded while the host
//! can still call into it.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use libloading::{Library, Symbol};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tamuco_plugin_sdk::{AbiError, ENTRY_SYMBOL, Handle, Manifest, PluginVTable, validate_vtable};

use crate::logging::logger::Logger;
use crate::protocol::plugin::{Capability, PLUGIN_API_VERSION, PluginManifest};

/// Entry point exported by every plugin `cdylib`.
type EntryFn = unsafe extern "C" fn() -> *const PluginVTable;

/// One loaded library plus its live plugin handle.
pub(crate) struct NativePlugin {
    table: PluginVTable,
    handle: Handle,
    path: PathBuf,
    // Dropped after the custom `Drop` impl destroys the plugin handle.
    _library: Option<Library>,
}

impl NativePlugin {
    #[allow(dead_code)]
    pub(crate) fn from_parts(
        table: PluginVTable,
        handle: Handle,
        library: Option<Library>,
    ) -> Self {
        Self {
            table,
            handle,
            path: PathBuf::new(),
            _library: library,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Calls one ABI operation. The host owns the instance and serializes
    /// access, so no locking is needed here.
    pub(crate) fn call<In, Out>(&self, operation: u32, input: &In) -> Result<Out, AbiError>
    where
        In: Serialize + ?Sized,
        Out: DeserializeOwned,
    {
        // SAFETY: `table` and `handle` come from the same loaded library and
        // the handle is alive until `Drop`.
        unsafe { tamuco_plugin_sdk::invoke(&self.table, self.handle, operation, input) }
    }

    /// Reads and validates the plugin manifest.
    pub(crate) fn manifest(&self) -> Result<Manifest, AbiError> {
        self.call(tamuco_plugin_sdk::op::MANIFEST, &())
    }
}

impl Drop for NativePlugin {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: the handle was created by this library's vtable. The SDK
            // shim catches a panic from the plugin destructor.
            unsafe { (self.table.destroy)(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

// SAFETY: the handle is an owned, opaque plugin instance; the library stays
// loaded while the handle exists, and the host serializes calls (client UI
// thread or server mutex). There is no shared aliasing across threads.
unsafe impl Send for NativePlugin {}

impl std::fmt::Debug for NativePlugin {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("NativePlugin")
            .field("path", &self.path)
            .field("table", &self.table)
            .finish_non_exhaustive()
    }
}

/// Scans `directory` for native libraries and loads every one it understands.
///
/// Errors are logged and the offending library is skipped. The returned order
/// is sorted by path so hook order is stable across runs.
pub(crate) fn load_native_plugins(directory: &Path, log: &Logger) -> Vec<NativePlugin> {
    if !directory.exists() {
        log.warn(&format!(
            "plugin directory {} does not exist; no plugins loaded",
            directory.display()
        ));
        return Vec::new();
    }

    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) => {
            log.warn(&format!(
                "failed to read plugin directory {}: {error}",
                directory.display()
            ));
            return Vec::new();
        }
    };

    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_library(path))
        .collect();
    paths.sort();

    if paths.is_empty() {
        log.info(&format!(
            "plugin directory {} has no native libraries",
            directory.display()
        ));
        return Vec::new();
    }

    let mut plugins = Vec::new();
    for path in paths {
        match load_library(&path) {
            Ok(plugin) => {
                log.info(&format!("loaded plugin {}", path.display()));
                plugins.push(plugin);
            }
            Err(error) => log.warn(&format!("skipping plugin {}: {error}", path.display())),
        }
    }
    plugins
}

fn is_library(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == OsStr::new(std::env::consts::DLL_EXTENSION))
}

fn load_library(path: &Path) -> Result<NativePlugin, String> {
    // SAFETY: loading a native library runs its initializers. Plugins are
    // operator-installed local artifacts, which is the trust model documented
    // in `docs/PLUGINS.md`.
    let library = unsafe { Library::new(path) }
        .map_err(|error| format!("failed to open library: {error}"))?;

    let table = {
        // SAFETY: the symbol is read from the library that was just loaded.
        let entry: Symbol<EntryFn> = unsafe { library.get(ENTRY_SYMBOL.as_bytes()) }
            .map_err(|error| format!("missing entry symbol {ENTRY_SYMBOL}: {error}"))?;
        // SAFETY: the entry function returns the plugin's static vtable.
        let table_ptr = unsafe { entry() };
        // SAFETY: `table_ptr` must be the vtable represented by the entry
        // symbol; the prefix check validates version and size before copying.
        unsafe { validate_vtable(table_ptr) }.map_err(|error| error.to_string())?;
        // SAFETY: validation succeeded, so the vtable prefix is readable.
        unsafe { *table_ptr }
    };

    // SAFETY: the vtable was just validated and belongs to `library`.
    let handle = unsafe { (table.create)() };
    if handle.is_null() {
        return Err("plugin constructor returned a null handle".to_string());
    }

    Ok(NativePlugin {
        table,
        handle,
        path: path.to_path_buf(),
        _library: Some(library),
    })
}

/// Converts the ABI manifest into the host manifest, rejecting an incompatible
/// API version or an unknown capability name.
pub(crate) fn host_manifest(manifest: Manifest) -> Result<PluginManifest, String> {
    let known: Vec<&str> = Capability::ALL
        .iter()
        .map(|capability| capability.as_str())
        .collect();
    manifest
        .validate(PLUGIN_API_VERSION, &known)
        .map_err(|error| error.to_string())?;

    let mut capabilities = Vec::with_capacity(manifest.capabilities.len());
    for name in &manifest.capabilities {
        let capability = Capability::from_name(name)
            .ok_or_else(|| format!("unknown plugin capability '{name}'"))?;
        capabilities.push(capability);
    }

    Ok(PluginManifest {
        id: manifest.id,
        name: manifest.name,
        api: manifest.api,
        required: manifest.required,
        capabilities,
    })
}
