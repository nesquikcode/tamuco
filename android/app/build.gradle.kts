// App module: packages the pre-built Rust library into a NativeActivity APK.

plugins {
    id("com.android.application")
}

// ABI selection.
//
// `-Pabis=arm64-v8a[,armeabi-v7a]` filters the packaged jniLibs and yields a
// single `app-release-unsigned.apk` (used by build.ps1 and local iteration).
//
// `-PabiSplits=true` instead lets AGP emit one APK per ABI plus a universal
// APK from a single `assembleRelease` invocation, which is what CI uses. The
// two modes are exclusive: ndk.abiFilters would otherwise leave a split APK
// without the ABI it is named after.
val abiFilter = (project.findProperty("abis") as String?)
    ?.split(",")
    ?.map { it.trim() }
    ?.filter { it.isNotEmpty() }
    ?.takeIf { it.isNotEmpty() }
val abiSplits = (project.findProperty("abiSplits") as String?)?.toBoolean() ?: false

android {
    namespace = "dev.tamuco.client"
    compileSdk = 34

    defaultConfig {
        applicationId = "dev.tamuco.client"
        minSdk = 26          // Vulkan 1.0 is mandatory from API 26+
        targetSdk = 34
        versionCode = (project.findProperty("versionCode") as String?)?.toIntOrNull() ?: 1
        versionName = (project.findProperty("versionName") as String?) ?: "0.1.0b"

        // ABI filter. Pass `-Pabis=arm64-v8a,armeabi-v7a` to select ABIs;
        // without it every ABI present in jniLibs is packaged (universal APK).
        if (abiFilter != null && !abiSplits) {
            ndk {
                abiFilters += abiFilter
            }
        }

        manifestPlaceholders["nativeLibraryName"] = "tamuco"
    }

    // One `assembleRelease` for every artifact: `app-<abi>-release-unsigned.apk`
    // for each ABI plus `app-universal-release-unsigned.apk`. All three share
    // the default versionCode; these APKs are published as CI artifacts, not
    // through Play, so no per-ABI versionCode override is needed.
    splits {
        abi {
            isEnable = abiSplits
            if (abiSplits) {
                reset()
                include("arm64-v8a", "armeabi-v7a")
                isUniversalApk = true
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
        }
        debug {
            isDebuggable = true
            isJniDebuggable = true
        }
    }

    // The Rust library is compiled externally via cargo-ndk; no CMake/ndk-build.
    externalNativeBuild {
        // Intentionally left empty.
    }

    sourceSets {
        getByName("main") {
            jniLibs.srcDirs("src/main/jniLibs")
        }
    }

    packaging {
        jniLibs {
            keepDebugSymbols += listOf("*/arm64-v8a/libtamuco.so")
        }
    }

    lint {
        abortOnError = false
        checkReleaseBuilds = false
    }
}

dependencies {
    implementation("androidx.core:core:1.12.0")
    implementation("androidx.core:core-splashscreen:1.0.1")
    implementation("androidx.biometric:biometric:1.1.0")
    implementation("androidx.media:media:1.7.1")
}
