//! Installer asset lookup, download and the platform-specific install step.

use std::{
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::*;

/// Upper bound for the downloaded installer. The APKs are well under 100 MiB.
const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;

pub(super) fn download_and_install(tag: &str, asset: &str) -> Result<(), String> {
    let target = download_path(tag);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("создать папку: {err}"))?;
    }

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .build();
    let url = download_url(tag, asset);
    let response = agent
        .get(&url)
        .set("User-Agent", USER_AGENT)
        .call()
        .map_err(|err| format!("скачивание не удалось: {err}"))?;
    let total = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|value| *value > 0);
    if total.is_some_and(|size| size > MAX_DOWNLOAD_BYTES) {
        return Err("файл обновления слишком большой".into());
    }

    let mut reader = response.into_reader();
    let staging = target.with_extension("part");
    let mut file = std::fs::File::create(&staging).map_err(|err| format!("открыть файл: {err}"))?;
    let mut buffer = [0u8; 64 * 1024];
    let mut written = 0u64;
    let mut last_report = Instant::now();
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|err| format!("чтение файла: {err}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|err| format!("запись файла: {err}"))?;
        written += read as u64;
        if written > MAX_DOWNLOAD_BYTES {
            let _ = std::fs::remove_file(&staging);
            return Err("файл обновления слишком большой".into());
        }
        if last_report.elapsed() >= Duration::from_millis(150) {
            last_report = Instant::now();
            let progress = total.map(|size| (written as f32 / size as f32).clamp(0.0, 1.0));
            set_status(UpdateStatus::Downloading { progress });
        }
    }
    file.flush().map_err(|err| format!("сброс файла: {err}"))?;
    drop(file);
    if written == 0 {
        let _ = std::fs::remove_file(&staging);
        return Err("GitHub вернул пустой файл".into());
    }
    if let Some(size) = total
        && written != size
    {
        let _ = std::fs::remove_file(&staging);
        return Err(format!("скачано {written} из {size} байт"));
    }
    if target.exists() {
        std::fs::remove_file(&target).map_err(|err| format!("удалить старый файл: {err}"))?;
    }
    std::fs::rename(&staging, &target).map_err(|err| format!("сохранить файл: {err}"))?;
    set_status(UpdateStatus::Downloading {
        progress: Some(1.0),
    });
    install(&target)
}

/// File name of the installer for this platform, or `None` when the updater
/// cannot install anything here.
pub fn asset_for(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("android", "aarch64") => Some("tamuco-arm64-v8a.apk"),
        ("android", "arm") => Some("tamuco-armeabi-v7a.apk"),
        ("windows", _) => Some("client-desktop.exe"),
        _ => None,
    }
}

pub fn download_url(tag: &str, asset: &str) -> String {
    format!("{RELEASES_URL}/{tag}/{asset}")
}

fn download_path(tag: &str) -> PathBuf {
    let file = format!("tamuco-{}.install", sanitize_tag(tag));
    #[cfg(target_os = "android")]
    {
        gpui_mobile::packages::path_provider::cache_directory()
            .map(|dir| dir.join("updates"))
            .unwrap_or_else(|_| std::env::temp_dir().join("tamuco-updates"))
            .join(file)
    }
    #[cfg(all(not(target_os = "android"), windows))]
    {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
            .unwrap_or_else(std::env::temp_dir)
            .join(file)
    }
    #[cfg(not(any(target_os = "android", windows)))]
    {
        std::env::temp_dir().join(file)
    }
}

fn sanitize_tag(tag: &str) -> String {
    tag.chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(target_os = "android")]
fn install(path: &Path) -> Result<(), String> {
    use gpui_mobile::android::jni::{activity, with_env};
    use jni::objects::JValue;

    let path = path.to_string_lossy().into_owned();
    with_env(|env| {
        let activity = activity(env)?;
        let path = env
            .new_string(path.clone())
            .map_err(|err| err.to_string())?;
        let accepted = env
            .call_method(
                &activity,
                jni::jni_str!("installUpdate"),
                jni::jni_sig!("(Ljava/lang/String;)Z"),
                &[JValue::Object(&path)],
            )
            .and_then(|value| value.z())
            .map_err(|err| err.to_string())?;
        if accepted {
            Ok(())
        } else {
            Err("установщик отклонил файл".to_string())
        }
    })
}

#[cfg(all(not(target_os = "android"), windows))]
fn install(path: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|err| format!("текущий exe: {err}"))?;
    let backup = PathBuf::from(format!("{}.old", exe.display()));
    let script = format!(
        "$ErrorActionPreference='SilentlyContinue'; \
         Start-Sleep -Milliseconds 800; \
         Move-Item -LiteralPath {exe} -Destination {backup} -Force; \
         Move-Item -LiteralPath {new} -Destination {exe} -Force; \
         Start-Process -FilePath {exe}; \
         Start-Sleep -Milliseconds 1500; \
         Remove-Item -LiteralPath {backup} -Force",
        exe = ps_quote(&exe.to_string_lossy()),
        backup = ps_quote(&backup.to_string_lossy()),
        new = ps_quote(&path.to_string_lossy()),
    );
    let mut command = std::process::Command::new("powershell");
    command.args([
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-Command",
        &script,
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
        .spawn()
        .map_err(|err| format!("запустить установщик: {err}"))?;
    std::process::exit(0);
}

#[cfg(all(not(target_os = "android"), not(windows)))]
fn install(_path: &Path) -> Result<(), String> {
    Err("обновление недоступно на этой платформе".into())
}

#[cfg(all(not(target_os = "android"), windows))]
fn ps_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}
