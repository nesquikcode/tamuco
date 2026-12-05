//! Symbols that bionic only exports above our minimum Android version.
//!
//! Some dependencies are compiled against a newer NDK and import such symbols
//! directly. The APK still supports API 26, so a device below the introducing
//! release fails to load `libtamuco.so` with `cannot locate symbol "..."`.
//! Defining the symbol here keeps those devices working; on newer releases the
//! bionic copy is equivalent.

use std::os::raw::{c_char, c_int};

unsafe extern "C" {
    fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
}

/// Bionic exports `android_get_device_api_level` since API 29 (`LIBC_Q`), but
/// `gpui-mobile` calls it unconditionally while the APK targets API 26 as its
/// minimum. Mirrors the bionic implementation by reading
/// `ro.build.version.sdk`, so devices on API 26–28 load and simply skip the
/// high-refresh-rate request.
#[unsafe(no_mangle)]
pub extern "C" fn android_get_device_api_level() -> c_int {
    // `PROP_VALUE_MAX` in bionic.
    const MAX_VALUE: usize = 92;
    let mut value = [0 as c_char; MAX_VALUE];
    let len =
        unsafe { __system_property_get(c"ro.build.version.sdk".as_ptr(), value.as_mut_ptr()) };
    if len <= 0 {
        return 0;
    }
    let bytes: Vec<u8> = value[..(len as usize).min(MAX_VALUE)]
        .iter()
        .map(|byte| *byte as u8)
        .collect();
    std::str::from_utf8(&bytes)
        .ok()
        .and_then(|sdk| sdk.trim().parse().ok())
        .unwrap_or(0)
}
