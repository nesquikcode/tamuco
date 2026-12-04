// Root build for the Tamuco Android app.
//
// The Rust native library is compiled separately with cargo-ndk and placed
// into app/src/main/jniLibs; Gradle only packages the APK around it.
//
//   cargo ndk -t arm64-v8a -o android/app/src/main/jniLibs --lib --release
//   cd android && ./gradlew assembleDebug

buildscript {
    repositories {
        google()
        mavenCentral()
    }
    dependencies {
        classpath("com.android.tools.build:gradle:8.5.2")
    }
}

tasks.register("clean", Delete::class) {
    delete(rootProject.layout.buildDirectory)
}

// Convenience task: build Rust (release) then the APK.
tasks.register("buildRustRelease") {
    group = "rust"
    description = "Compile the Rust native library for arm64-v8a using cargo-ndk."
    workingDir = rootProject.projectDir.parentFile // -> project root
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-o", "android/app/src/main/jniLibs",
        "--lib",
        "build", "--release"
    )
}

tasks.register("buildAll") {
    group = "rust"
    description = "Build the Rust library (release) and assemble the APK."
    dependsOn("buildRustRelease")
    finalizedBy(":app:assembleDebug")
}
