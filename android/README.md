# Tamuco Android build

The Android app is a `NativeActivity` that loads `libtamuco.so`. The Rust
library is compiled separately with `cargo-ndk`; Gradle only packages the APK.

## Prerequisites

- Rust with the Android target:

  ```
  rustup target add aarch64-linux-android
  cargo install cargo-ndk
  ```

- Android SDK + NDK. Set the environment variables used by `cargo-ndk`
  (it reads `ANDROID_NDK_HOME` / `ANDROID_HOME`, or falls back to
  `ndk/<version>` inside the SDK):

  ```
  ANDROID_HOME  = <sdk dir>        # e.g. %LOCALAPPDATA%\Android\Sdk
  ANDROID_NDK_HOME = <sdk>\ndk\27.x.y
  ```

- JDK 17+ for Gradle (Android Gradle Plugin 8.5+).

## Build the APK

From the repository root:

```
# 1. Compile the native library into app/src/main/jniLibs
cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs --lib build --release

# 2. Package the APK
cd android
gradlew.bat assembleDebug        # -> app/build/outputs/apk/debug/app-debug.apk
```

Or in one step from the repository root (requires `gradle` on PATH):

```
cd android && gradlew buildAll
```

## Install

```
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

Notes:

- The APK targets `arm64-v8a` (API 26+, Vulkan/GLES). Add more `abiFilters`
  in `app/build.gradle.kts` and pass matching `-t` flags to `cargo-ndk`.
- Text input currently uses the NativeActivity key pipeline. For full IME
  (soft keyboard) support, switch the manifest activity to
  `GpuiInputActivity` as described in the gpui-mobile README.
