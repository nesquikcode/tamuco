//! Android bridge for the device media library.
//!
//! Every call goes through the static helpers of
//! `dev.gpui.mobile.GpuiMediaLibrary` (Java): MediaStore queries, runtime
//! permission checks/requests, cached JPEG thumbnail generation and the
//! content-URI import that reuses `GpuiPathPicker.importUri`.
//!
//! All functions here are blocking (JNI, ContentResolver, file I/O) and run on
//! the listing / thumbnail / permission worker threads, never on the render
//! thread. Runtime permission checks and requests use
//! `GpuiPermissions`/`GpuiPermissionActivity` like
//! `gpui_mobile::packages::permission_handler` does; the request blocks the
//! calling worker until the system dialog is answered.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{Image, ImageFormat};
use gpui_mobile::android::jni::{activity, find_app_class, get_string, with_env};
use jni::objects::{JObject, JObjectArray, JValue};

use super::{LoadResult, MediaItem, MediaSource, MediaTab, parse_android_row};

const HELPER_CLASS: &str = "dev.gpui.mobile.GpuiMediaLibrary";

/// Whether the runtime permissions required for `tab` are granted. A missing
/// permission is `Ok(false)`, a JNI/Java failure is `Err`.
pub(super) fn has_tab_permission(tab: MediaTab) -> Result<bool, String> {
    with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, HELPER_CLASS)?;
        env.call_static_method(
            &class,
            jni::jni_str!("hasTabPermission"),
            jni::jni_sig!("(Landroid/app/Activity;I)Z"),
            &[JValue::Object(&activity), JValue::Int(tab.index() as i32)],
        )
        .and_then(|value| value.z())
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
}

/// Shows the system permission dialog for `tab`. Blocking; must run on a
/// worker thread. Returns whether every required permission is now granted.
pub(super) fn request_permission(tab: MediaTab) -> bool {
    with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, HELPER_CLASS)?;
        env.call_static_method(
            &class,
            jni::jni_str!("requestTabPermissions"),
            jni::jni_sig!("(Landroid/app/Activity;I)Z"),
            &[JValue::Object(&activity), JValue::Int(tab.index() as i32)],
        )
        .and_then(|value| value.z())
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .unwrap_or(false)
}

/// Opens the app's system settings page (permission fallback after a denial).
pub(super) fn open_settings() -> bool {
    with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, HELPER_CLASS)?;
        env.call_static_method(
            &class,
            jni::jni_str!("openSettings"),
            jni::jni_sig!("(Landroid/app/Activity;)Z"),
            &[JValue::Object(&activity)],
        )
        .and_then(|value| value.z())
        .map_err(|error| {
            env.exception_clear();
            error.to_string()
        })
    })
    .unwrap_or(false)
}

/// Lists one page of `tab`. Checks the runtime permission first; a missing
/// permission is reported as [`LoadResult::NeedsPermission`] and the UI keeps
/// its permission prompt. `SecurityException` from MediaStore is caught by
/// the Java helper, which returns `null` instead of crashing the listing; the
/// permission is re-checked here so a grant revoked between the check and the
/// query still maps to [`LoadResult::NeedsPermission`] (never to an empty
/// `Ready`/`Granted` library). A genuinely empty library stays `Page { items:
/// [] }`/`Ready`/`Granted`.
pub(super) fn load_page(tab: MediaTab, offset: usize, page_size: usize) -> LoadResult {
    match has_tab_permission(tab) {
        Ok(true) => {}
        Ok(false) => return LoadResult::NeedsPermission,
        Err(error) => return LoadResult::Failed(format!("не удалось проверить доступ: {error}")),
    }
    // One extra row tells us whether another page exists without a second query.
    match query_tab(tab, offset, page_size.saturating_add(1)) {
        Ok(rows) => {
            let has_more = rows.len() > page_size;
            let consumed = rows.len().min(page_size);
            let items = rows
                .iter()
                .take(page_size)
                .filter_map(|row| parse_android_row(row))
                .collect();
            LoadResult::Page {
                items,
                has_more,
                consumed,
            }
        }
        Err(error) => {
            // `queryTab` returns null on SecurityException / provider failure.
            // Re-check the permission: a revoked grant must show the
            // «Разрешить доступ» prompt, not a bare error.
            match has_tab_permission(tab) {
                Ok(false) => LoadResult::NeedsPermission,
                _ => LoadResult::Failed(format!("не удалось прочитать медиатеку: {error}")),
            }
        }
    }
}

/// Calls `GpuiMediaLibrary.queryTab` and returns its encoded rows.
fn query_tab(tab: MediaTab, offset: usize, limit: usize) -> Result<Vec<String>, String> {
    let offset = i32::try_from(offset).unwrap_or(i32::MAX);
    let limit = i32::try_from(limit).unwrap_or(i32::MAX);
    with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, HELPER_CLASS)?;
        let result = env
            .call_static_method(
                &class,
                jni::jni_str!("queryTab"),
                jni::jni_sig!("(Landroid/app/Activity;III)[Ljava/lang/String;"),
                &[
                    JValue::Object(&activity),
                    JValue::Int(tab.index() as i32),
                    JValue::Int(offset),
                    JValue::Int(limit),
                ],
            )
            .and_then(|value| value.l())
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
        if result.is_null() {
            return Err("MediaStore query failed".to_string());
        }
        let array = unsafe { JObjectArray::<JObject>::from_raw(env, result.as_raw()) };
        let len = match array.len(env) {
            Ok(len) => len,
            Err(error) => {
                env.exception_clear();
                return Err(error.to_string());
            }
        };
        let mut rows = Vec::with_capacity(len);
        for index in 0..len {
            // Each element is a JNI local reference: without a per-row local
            // frame (or an explicit delete) a page of PAGE_SIZE rows would
            // pin one local ref per row until the native call returns.
            let row = match env.with_local_frame(8, |env| -> Result<String, jni::errors::Error> {
                let element: JObject = array.get_element(env, index)?;
                Ok(get_string(env, &element))
            }) {
                Ok(row) => row,
                Err(error) => {
                    env.exception_clear();
                    return Err(error.to_string());
                }
            };
            if !row.is_empty() {
                rows.push(row);
            }
        }
        Ok(rows)
    })
}

/// Generates (or reuses) a cached JPEG thumbnail for the content URI `uri`.
/// `key` is the hex file name computed by the Rust side. Runs on a thumbnail
/// worker; returns `None` when the platform cannot produce a thumbnail.
pub(super) fn thumbnail(item: &MediaItem, key: &str) -> Option<Arc<Image>> {
    let MediaSource::ContentUri(uri) = &item.source else {
        return None;
    };
    let path = with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, HELPER_CLASS)?;
        let j_uri = env
            .new_string(uri.as_str())
            .map_err(|error| error.to_string())?;
        let j_key = env.new_string(key).map_err(|error| error.to_string())?;
        let result = env
            .call_static_method(
                &class,
                jni::jni_str!("thumbnail"),
                jni::jni_sig!(
                    "(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"
                ),
                &[
                    JValue::Object(&activity),
                    JValue::Object(&j_uri),
                    JValue::Object(&j_key),
                ],
            )
            .and_then(|value| value.l())
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
        if result.is_null() {
            return Ok(None);
        }
        let path = get_string(env, &result);
        Ok((!path.is_empty()).then_some(path))
    })
    .ok()
    .flatten()?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(Arc::new(Image::from_bytes(ImageFormat::Jpeg, bytes)))
}

/// Copies the content URI into `cache/gpui-import-<uuid>/<display_name>` via
/// `GpuiMediaLibrary.importMedia` and returns the cached path. Blocking — call
/// from a worker/background executor, never from the render thread.
pub(super) fn import(item: &MediaItem) -> Result<PathBuf, String> {
    let MediaSource::ContentUri(uri) = &item.source else {
        return Err("выбранный файл недоступен".to_string());
    };
    let path = with_env(|env| {
        let activity = activity(env)?;
        let class = find_app_class(env, HELPER_CLASS)?;
        let j_uri = env
            .new_string(uri.as_str())
            .map_err(|error| error.to_string())?;
        let result = env
            .call_static_method(
                &class,
                jni::jni_str!("importMedia"),
                jni::jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)Ljava/lang/String;"),
                &[JValue::Object(&activity), JValue::Object(&j_uri)],
            )
            .and_then(|value| value.l())
            .map_err(|error| {
                env.exception_clear();
                error.to_string()
            })?;
        if result.is_null() {
            return Ok(None);
        }
        let path = get_string(env, &result);
        Ok((!path.is_empty()).then_some(path))
    })?;
    path.map(PathBuf::from)
        .ok_or_else(|| "не удалось скопировать выбранный файл".to_string())
}
