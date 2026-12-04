// App module: packages the pre-built Rust library into a NativeActivity APK.

plugins {
    id("com.android.application")
}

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
        val abis = (project.findProperty("abis") as String?)
            ?.split(",")
            ?.map { it.trim() }
            ?.filter { it.isNotEmpty() }
        ndk {
            if (abis != null && abis.isNotEmpty()) {
                abiFilters += abis
            }
        }

        manifestPlaceholders["nativeLibraryName"] = "tamuco"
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
