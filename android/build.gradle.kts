// Root build for the Tamuco Android app.
//
// The Rust native library is compiled separately with cargo-ndk and placed
// into app/src/main/jniLibs; Gradle only packages the APK around it.
//
//   cargo ndk -t arm64-v8a -P 34 -o app/src/main/jniLibs --lib build --release
//   gradlew.bat assembleDebug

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

// One-shot: compile the Rust library (release) then assemble the APK.
tasks.register<Exec>("buildRustRelease") {
    group = "rust"
    description = "Compile the Rust native library for arm64-v8a using cargo-ndk."
    workingDir = rootProject.projectDir.parentFile // -> project root
    commandLine(
        "cargo", "ndk",
        "-t", "arm64-v8a",
        "-P", "34",
        "-o", "android/app/src/main/jniLibs",
        "--lib",
        "build", "--release", "--features", "mobile,client"
    )
}

tasks.register("buildAll") {
    group = "rust"
    description = "Build the Rust library (release) and assemble the APK."
    dependsOn("buildRustRelease")
    finalizedBy(":app:assembleDebug")
}
