//! `POST /update/apply` — replaces a local installation with a newer release:
//! the plugin folder and the backend binary, nothing else.
//!
//! The manifest (`scripts/generate_update_manifest.py`) names one plugin zip
//! and one binary per platform. Both are downloaded and verified before
//! anything on disk changes. Then the binary is swapped, the plugin files are
//! written, and only after both worked does the caller get its answer and the
//! backend restart — a failure is always in the response, never only in the log.
//!
//! The installers put the backend where only an administrator can write
//! (`/Applications/LrGeniusAI/Server` belongs to root, `Program Files` to the
//! system). There the swap runs through the operating system's own password
//! prompt ([`swap_elevated`]); a writable folder needs no prompt.
//!
//! What ships beside the binary (the MLX sidecar, the llama.cpp DLLs) is not
//! part of an update. The manifest says which companions a binary was built
//! with; if they differ from this build's, only the full installer will do.
//!
//! Loopback-only: a remote caller must not trigger local file writes. The
//! caller supplies the manifest, so its checksums prove nothing about where
//! the files came from: every URL in it has to be one of this project's own
//! release files on GitHub ([`official_url`]), and every plugin file has to
//! stay inside the plugin folder. Like every route, it also needs the access
//! token (`crate::api_auth`).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Json, Response};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::state::AppState;

/// The binary is around 100 MB; this has to be enough on a slow line. The
/// plugin waits longer than this for its answer (`SearchIndexAPI.applyUpdate`).
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(1500);

/// One update at a time: two would stage to the same file.
static RUNNING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn router() -> axum::Router<Arc<AppState>> {
    axum::Router::new().route("/update/apply", axum::routing::post(update_apply))
}

/// Maps this build's OS/arch to the manifest's platform keys (must match
/// `scripts/generate_update_manifest.py`'s `--binary PLATFORM=PATH` keys).
fn platform_key() -> &'static str {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "macos-arm64",
        ("windows", "x86_64") => "windows-x64",
        ("linux", "x86_64") => "linux-x64",
        _ => "unsupported",
    }
}

/// Where this project publishes releases.
const OFFICIAL_HOST: &str = "github.com";
const OFFICIAL_PATH: &str = "/LrGenius/LrGeniusAI/releases/download/";

/// Whether `url` is one of this project's own release files. Checked on the
/// parsed URL, so `..` segments, a port or a user name cannot dress up
/// another address as one.
fn official_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.host_str() == Some(OFFICIAL_HOST)
        && parsed.path().starts_with(OFFICIAL_PATH)
}

/// A relative path with no `..`, so joining it to the plugin folder cannot
/// leave the folder.
fn stays_inside(rel_path: &str) -> bool {
    let path = Path::new(rel_path);
    !rel_path.is_empty()
        && path
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Why an update did not happen, as the response the plugin gets.
#[derive(Debug)]
struct Failure {
    status: StatusCode,
    message: String,
    /// Set when only the full installer can install this release.
    installer_url: Option<String>,
}

impl Failure {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            installer_url: None,
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        log::error!("Update not applied: {}", self.message);
        let mut body = json!({"error": self.message});
        if let Some(url) = self.installer_url {
            body["installer_required"] = json!(true);
            body["release_url"] = json!(url);
        }
        (self.status, Json(body)).into_response()
    }
}

#[derive(Debug, PartialEq)]
struct Asset {
    url: String,
    sha256: String,
}

#[derive(Debug, PartialEq)]
struct Plan {
    binary: Asset,
    plugin: Asset,
}

fn asset(entry: &Value, what: &str) -> Result<Asset, Failure> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str).unwrap_or("");
    let url = text("url");
    let sha256 = text("sha256").to_lowercase();
    if !official_url(url) {
        return Err(Failure::new(
            StatusCode::FORBIDDEN,
            format!(
                "refused to download {url}: updates only come from LrGeniusAI's own releases on GitHub"
            ),
        ));
    }
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Failure::internal(format!(
            "the update manifest has no valid checksum for the {what}"
        )));
    }
    Ok(Asset {
        url: url.to_string(),
        sha256,
    })
}

/// What to download for `platform`, or why this release cannot be installed
/// this way. `companions` is what this build ships with
/// ([`lrg_common::version::backend_companions`]).
fn plan(manifest: &Value, platform: &str, companions: Option<&str>) -> Result<Plan, Failure> {
    let installer_needed = |reason: &str| Failure {
        status: StatusCode::CONFLICT,
        message: format!("{reason} Please install it with the full installer."),
        installer_url: Some(
            manifest
                .get("release_url")
                .and_then(Value::as_str)
                .filter(|u| u.starts_with("https://github.com/LrGenius/LrGeniusAI/"))
                .unwrap_or("https://github.com/LrGenius/LrGeniusAI/releases/latest")
                .to_string(),
        ),
    };
    // Manifests from before this key existed list plugin files one by one and
    // carry no usable binary, so a missing key means the installer too.
    if manifest.get("installer_required").and_then(Value::as_bool) != Some(false) {
        return Err(installer_needed(
            "This release cannot be installed from inside Lightroom.",
        ));
    }
    let Some(binary) = manifest.get("platforms").and_then(|p| p.get(platform)) else {
        return Err(installer_needed(&format!(
            "This release has no update for this computer ({platform})."
        )));
    };
    let wanted = binary.get("companions").and_then(Value::as_str);
    if wanted.is_none() || wanted != companions {
        return Err(installer_needed(
            "This release also replaces components of the local AI engine.",
        ));
    }
    Ok(Plan {
        binary: asset(binary, "backend")?,
        plugin: asset(manifest.get("plugin").unwrap_or(&Value::Null), "plugin")?,
    })
}

async fn update_apply(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    body: Option<Json<Value>>,
) -> Response {
    if !addr.ip().is_loopback() {
        return Failure::new(
            StatusCode::FORBIDDEN,
            "update endpoint only available on local backend",
        )
        .into_response();
    }

    let data = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let manifest = data.get("manifest").filter(|m| !m.is_null()).cloned();
    let plugin_path = data
        .get("plugin_path")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let (Some(manifest), Some(plugin_path)) = (manifest, plugin_path) else {
        return Failure::new(
            StatusCode::BAD_REQUEST,
            "manifest and plugin_path are required",
        )
        .into_response();
    };

    // In a task of its own: a caller that hangs up must not leave the update
    // half done.
    match tokio::spawn(async move { run_update(&state, &manifest, &plugin_path).await }).await {
        Ok(Ok(())) => Json(json!({
            "status": "success",
            "message": "Update installed; the backend is restarting.",
        }))
        .into_response(),
        Ok(Err(failure)) => failure.into_response(),
        Err(e) => {
            Failure::internal(format!("the update stopped unexpectedly: {e}")).into_response()
        }
    }
}

async fn run_update(
    state: &Arc<AppState>,
    manifest: &Value,
    plugin_path: &Path,
) -> Result<(), Failure> {
    let Ok(_running) = RUNNING.try_lock() else {
        return Err(Failure::new(
            StatusCode::CONFLICT,
            "an update is already being installed",
        ));
    };
    let plan = plan(
        manifest,
        platform_key(),
        lrg_common::version::backend_companions(),
    )?;
    let current_exe = std::env::current_exe()
        .map_err(|e| Failure::internal(format!("could not resolve current executable: {e}")))?;
    check_plugin_folder(plugin_path).map_err(Failure::internal)?;

    // Everything that can fail without touching the installation comes first.
    let client = reqwest::Client::new();
    let plugin_zip = download(&client, &plan.plugin).await?;
    let plugin_files = read_plugin_zip(&plugin_zip).map_err(Failure::internal)?;
    let binary = download(&client, &plan.binary).await?;

    // Blocking: the elevated swap waits for the user to answer a prompt.
    let exe = current_exe.clone();
    let sha256 = plan.binary.sha256.clone();
    tokio::task::spawn_blocking(move || swap_binary(&exe, &binary, &sha256))
        .await
        .map_err(|e| Failure::internal(format!("replacing the backend failed: {e}")))?
        .map_err(Failure::internal)?;

    let written = write_plugin_files(plugin_path, &plugin_files);

    log::info!("Backend replaced; restarting");
    *state.relaunch_after_shutdown.lock().unwrap() = Some(current_exe);
    let state = state.clone();
    tokio::spawn(async move {
        // Lets the response out first.
        tokio::time::sleep(Duration::from_secs(1)).await;
        state.shutdown.notify_one();
    });

    written.map_err(|e| {
        Failure::internal(format!(
            "The backend was updated, but the plugin was not ({e}). Install the plugin with the full installer from the releases page."
        ))
    })
}

async fn download(client: &reqwest::Client, asset: &Asset) -> Result<Vec<u8>, Failure> {
    log::info!("Downloading {}", asset.url);
    let failed = |e: reqwest::Error| Failure::internal(format!("failed to download update: {e}"));
    let bytes = client
        .get(&asset.url)
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(failed)?
        .bytes()
        .await
        .map_err(failed)?;
    if sha256_hex(&bytes) != asset.sha256 {
        return Err(Failure::internal(format!(
            "{} failed checksum verification",
            asset.url
        )));
    }
    Ok(bytes.to_vec())
}

/// Refuses a folder that is not an installed plugin, or that cannot be written
/// to — before the backend is replaced, so the two cannot end up on different
/// versions over it.
fn check_plugin_folder(plugin_path: &Path) -> Result<(), String> {
    if !plugin_path.join("Info.lua").is_file() {
        return Err(format!(
            "{} is not the LrGeniusAI plugin folder",
            plugin_path.display()
        ));
    }
    let probe = plugin_path.join(".lrgenius-update-probe");
    std::fs::write(&probe, b"")
        .and_then(|()| std::fs::remove_file(&probe))
        .map_err(|e| {
            format!(
                "the plugin folder {} is not writable: {e}",
                plugin_path.display()
            )
        })
}

/// The files of the plugin zip, relative to the plugin folder: the zip holds
/// one `LrGeniusAI.lrplugin` folder, whose name is dropped so the update lands
/// in the folder Lightroom has registered, whatever that is called.
fn read_plugin_zip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let bad = |e: String| format!("the plugin download is not usable: {e}");
    let mut archive =
        zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(|e| bad(e.to_string()))?;
    let mut files = Vec::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| bad(e.to_string()))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().map_err(|e| bad(e.to_string()))?.into_owned();
        let rel = match name.split_once('/') {
            Some((_, rel)) if stays_inside(rel) => rel.to_string(),
            _ => return Err(bad(format!("unexpected path {name}"))),
        };
        let mut content = Vec::new();
        entry
            .read_to_end(&mut content)
            .map_err(|e| bad(e.to_string()))?;
        files.push((rel, content));
    }
    if !files.iter().any(|(rel, _)| rel == "Info.lua") {
        return Err(bad("it has no Info.lua".to_string()));
    }
    Ok(files)
}

/// Writes every file even after one failed, so a single bad one leaves as
/// little as possible on the old version. Files a release no longer has stay
/// behind; nothing loads them.
fn write_plugin_files(plugin_path: &Path, files: &[(String, Vec<u8>)]) -> Result<(), String> {
    let mut errors = Vec::new();
    for (rel, content) in files {
        let dest = plugin_path.join(rel);
        let result = match dest.parent() {
            Some(parent) => std::fs::create_dir_all(parent),
            None => Ok(()),
        }
        .and_then(|()| std::fs::write(&dest, content));
        if let Err(e) = result {
            errors.push(format!("{rel}: {e}"));
        }
    }
    match errors.len() {
        0 => Ok(()),
        n if n > 3 => Err(format!("{}; and {} more", errors[..3].join("; "), n - 3)),
        _ => Err(errors.join("; ")),
    }
}

fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    exe.with_file_name(name)
}

/// Puts `binary` in the place of the running `exe`. Renaming works while the
/// old one runs, on Windows too, where overwriting or deleting does not.
fn swap_binary(exe: &Path, binary: &[u8], sha256: &str) -> Result<(), String> {
    let staged = sibling(exe, ".update");
    match std::fs::write(&staged, binary) {
        Ok(()) => swap_direct(exe, &staged).map_err(|e| {
            let _ = std::fs::remove_file(&staged);
            format!("replacing the backend failed: {e}")
        }),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            log::info!(
                "{} is not writable; asking for administrator rights",
                staged.display()
            );
            let temp = std::env::temp_dir().join(format!("lrgenius-{}", uuid::Uuid::new_v4()));
            std::fs::write(&temp, binary).map_err(|e| format!("failed to stage update: {e}"))?;
            let result = swap_elevated(exe, &temp, sha256);
            let _ = std::fs::remove_file(&temp);
            result
        }
        Err(e) => {
            let _ = std::fs::remove_file(&staged);
            Err(format!("failed to stage update: {e}"))
        }
    }
}

fn swap_direct(exe: &Path, staged: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(staged, std::fs::Permissions::from_mode(0o755))?;
    }
    let old = sibling(exe, ".old");
    let _ = std::fs::remove_file(&old); // left by the previous update
    std::fs::rename(exe, &old)?;
    std::fs::rename(staged, exe).inspect_err(|_| {
        // Without this the installation would have no backend at all.
        if let Err(e) = std::fs::rename(&old, exe) {
            log::error!("Could not restore the previous backend: {e}");
        }
    })
}

const NO_PERMISSION: &str = "The update needs an administrator's permission to replace the backend, and did not get it. Nothing was changed; start the update again and confirm the prompt, or use the full installer.";

/// The swap as an administrator. `source` lies where any program of this user
/// can write, so the copy is checked again once it is in the protected folder.
fn swap_elevated(exe: &Path, source: &Path, sha256: &str) -> Result<(), String> {
    let mut command = if cfg!(target_os = "macos") {
        macos_elevated_command(exe, source, sha256)
    } else if cfg!(windows) {
        windows_elevated_command(exe, source, sha256)
    } else {
        return Err(format!(
            "no permission to replace {}; update it the way it was installed",
            exe.display()
        ));
    };
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not ask for administrator rights: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // osascript reports a cancelled prompt as error -128; the PowerShell
    // wrapper exits with REFUSED.
    if stderr.contains("(-128)") || output.status.code() == Some(REFUSED) {
        return Err(NO_PERMISSION.to_string());
    }
    Err(format!(
        "replacing the backend as administrator failed ({}): {}",
        output.status,
        stderr.trim()
    ))
}

/// Exit code of the PowerShell wrapper when Windows did not start the
/// elevated process.
const REFUSED: i32 = 44;

/// `$1` the backend, `$2` the downloaded one, `$3` its SHA-256.
const MACOS_SWAP: &str = r#"set -e
trap 'rm -f "$1.update"' EXIT
cp "$2" "$1.update"
echo "$3  $1.update" | shasum -a 256 -c - >/dev/null
chmod 755 "$1.update"
mv -f "$1.update" "$1""#;

/// Everything variable travels as an argument and is quoted by AppleScript
/// itself, so no path can become part of the script.
fn macos_elevated_command(exe: &Path, source: &Path, sha256: &str) -> std::process::Command {
    let mut command = std::process::Command::new("/usr/bin/osascript");
    for line in [
        "on run argv",
        "set cmd to \"/bin/sh -c \" & quoted form of item 1 of argv & \" sh\"",
        "repeat with i from 2 to count of argv",
        "set cmd to cmd & \" \" & quoted form of item i of argv",
        "end repeat",
        "do shell script cmd with prompt \"LrGeniusAI wants to install an update of its backend.\" with administrator privileges",
        "end run",
    ] {
        command.arg("-e").arg(line);
    }
    command.arg(MACOS_SWAP).arg(exe).arg(source).arg(sha256);
    command
}

/// A PowerShell single-quoted string: only `'` is special in it.
fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The script the elevated PowerShell runs. No double quotes: it is passed on
/// inside a pair of them, which a Windows path cannot contain either.
fn windows_swap_script(exe: &Path, source: &Path, sha256: &str) -> String {
    let quoted = |p: &Path| ps_quote(&p.to_string_lossy());
    let staged = quoted(&sibling(exe, ".update"));
    let old = quoted(&sibling(exe, ".old"));
    let exe = quoted(exe);
    let source = quoted(source);
    let sha256 = ps_quote(sha256);
    format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ \
         Copy-Item -LiteralPath {source} -Destination {staged} -Force; \
         if ((Get-FileHash -Algorithm SHA256 -LiteralPath {staged}).Hash -ne {sha256}) {{ exit 3 }}; \
         Remove-Item -LiteralPath {old} -Force -ErrorAction SilentlyContinue; \
         Move-Item -LiteralPath {exe} -Destination {old} -Force; \
         try {{ Move-Item -LiteralPath {staged} -Destination {exe} }} \
         catch {{ Move-Item -LiteralPath {old} -Destination {exe}; exit 2 }}; \
         exit 0 }} catch {{ exit 1 }}"
    )
}

fn windows_elevated_command(exe: &Path, source: &Path, sha256: &str) -> std::process::Command {
    let powershell = format!(
        r"{}\System32\WindowsPowerShell\v1.0\powershell.exe",
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string())
    );
    let inner = format!(
        "-NoProfile -NonInteractive -Command \"{}\"",
        windows_swap_script(exe, source, sha256)
    );
    let outer = format!(
        "try {{ $p = Start-Process -FilePath {} -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList {}; exit $p.ExitCode }} catch {{ exit {REFUSED} }}",
        ps_quote(&powershell),
        ps_quote(&inner)
    );
    let mut command = std::process::Command::new(&powershell);
    command.args(["-NoProfile", "-NonInteractive", "-Command", &outer]);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn manifest() -> Value {
        json!({
            "installer_required": false,
            "release_url": "https://github.com/LrGenius/LrGeniusAI/releases/tag/v4.0.0",
            "platforms": {"macos-arm64": {
                "url": "https://github.com/LrGenius/LrGeniusAI/releases/download/v4.0.0/lrgenius-server-macos-arm64",
                "sha256": SHA,
                "companions": "mlx-1",
            }},
            "plugin": {
                "url": "https://github.com/LrGenius/LrGeniusAI/releases/download/v4.0.0/plugin.zip",
                "sha256": SHA,
            },
        })
    }

    fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, content) in files {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn a_matching_release_is_planned() {
        let plan = plan(&manifest(), "macos-arm64", Some("mlx-1")).unwrap();
        assert!(plan.binary.url.ends_with("lrgenius-server-macos-arm64"));
        assert!(plan.plugin.url.ends_with("plugin.zip"));
    }

    #[test]
    fn what_only_the_installer_can_do_names_the_installer() {
        let mut flagged = manifest();
        flagged["installer_required"] = json!(true);
        let mut old_format = manifest();
        old_format
            .as_object_mut()
            .unwrap()
            .remove("installer_required");
        for (manifest, platform, companions) in [
            (flagged, "macos-arm64", Some("mlx-1")),
            (old_format, "macos-arm64", Some("mlx-1")),
            (manifest(), "windows-x64", Some("mlx-1")),
            (manifest(), "macos-arm64", Some("mlx-2")),
            (manifest(), "macos-arm64", None),
        ] {
            let failure = plan(&manifest, platform, companions).unwrap_err();
            assert_eq!(failure.status, StatusCode::CONFLICT);
            assert!(failure.installer_url.unwrap().ends_with("/v4.0.0"));
        }
    }

    #[test]
    fn foreign_or_unverifiable_files_are_refused() {
        let mut foreign = manifest();
        foreign["plugin"]["url"] = json!("https://evil.example/plugin.zip");
        let failure = plan(&foreign, "macos-arm64", Some("mlx-1")).unwrap_err();
        assert_eq!(failure.status, StatusCode::FORBIDDEN);

        let mut unchecked = manifest();
        unchecked["platforms"]["macos-arm64"]["sha256"] = json!("");
        assert!(plan(&unchecked, "macos-arm64", Some("mlx-1")).is_err());
    }

    #[test]
    fn only_the_projects_own_releases_are_downloaded() {
        assert!(official_url(
            "https://github.com/LrGenius/LrGeniusAI/releases/download/v3.0.0/lrgenius-server-macos-arm64"
        ));
        for url in [
            "http://github.com/LrGenius/LrGeniusAI/releases/download/v3.0.0/x",
            "https://github.com/someone/else/releases/download/v1/x",
            "https://github.com/LrGenius/LrGeniusAI/releases/download/../../../someone/else/x",
            "https://github.com:8443/LrGenius/LrGeniusAI/releases/download/v1/x",
            "https://github.com@evil.example/LrGenius/LrGeniusAI/releases/download/v1/x",
            "https://evil.example/LrGenius/LrGeniusAI/releases/download/v1/x",
            "https://github.com/LrGenius/LrGeniusAI/archive/main.zip",
            "not a url",
        ] {
            assert!(!official_url(url), "{url}");
        }
    }

    #[test]
    fn the_plugin_zip_lands_in_the_registered_folder() {
        let dir = tempfile::tempdir().unwrap();
        let plugin = dir.path().join("Renamed.lrplugin");
        std::fs::create_dir(&plugin).unwrap();
        assert!(check_plugin_folder(&plugin).is_err());
        std::fs::write(plugin.join("Info.lua"), "old").unwrap();
        check_plugin_folder(&plugin).unwrap();

        let files = read_plugin_zip(&zip_of(&[
            ("LrGeniusAI.lrplugin/Info.lua", "new"),
            ("LrGeniusAI.lrplugin/sub/A.lua", "a"),
        ]))
        .unwrap();
        write_plugin_files(&plugin, &files).unwrap();
        let read = |p: &str| std::fs::read_to_string(plugin.join(p)).unwrap();
        assert_eq!(read("Info.lua"), "new");
        assert_eq!(read("sub/A.lua"), "a");
        assert_eq!(std::fs::read_dir(&plugin).unwrap().count(), 2);
    }

    #[test]
    fn a_plugin_zip_cannot_leave_the_folder() {
        for name in ["P/../../x.lua", "Info.lua", "P//etc/passwd"] {
            let zip = zip_of(&[("P/Info.lua", ""), (name, "")]);
            assert!(read_plugin_zip(&zip).is_err(), "{name}");
        }
        assert!(read_plugin_zip(&zip_of(&[("P/Other.lua", "")])).is_err());
        assert!(read_plugin_zip(b"Not Found").is_err());
    }

    #[test]
    fn a_writable_backend_is_swapped_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("lrgenius-server.exe");
        std::fs::write(&exe, "old").unwrap();
        for round in ["one", "two"] {
            swap_binary(&exe, round.as_bytes(), "unused").unwrap();
            assert_eq!(std::fs::read_to_string(&exe).unwrap(), round);
        }
        assert!(!sibling(&exe, ".update").exists());
    }

    /// The script the administrator prompt runs, without the prompt.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_elevated_macos_script_checks_what_it_installs() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("it's a server");
        let source = dir.path().join("new one");
        std::fs::write(&exe, "old").unwrap();
        std::fs::write(&source, "new").unwrap();
        let run = |sha: &str| {
            std::process::Command::new("/bin/sh")
                .args(["-c", MACOS_SWAP, "sh"])
                .args([&exe, &source])
                .arg(sha)
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        assert!(!run(SHA));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        assert!(!sibling(&exe, ".update").exists());
        assert!(run(&sha256_hex(b"new")));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    }

    /// The script the UAC prompt runs, without the prompt.
    #[cfg(windows)]
    #[test]
    fn the_elevated_windows_script_checks_what_it_installs() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("it's a server.exe");
        let source = dir.path().join("new one");
        std::fs::write(&exe, "old").unwrap();
        std::fs::write(&source, "new").unwrap();
        let run = |sha: &str| {
            std::process::Command::new("powershell.exe")
                .args(["-NoProfile", "-NonInteractive", "-Command"])
                .arg(windows_swap_script(&exe, &source, sha))
                .status()
                .unwrap()
                .code()
        };
        assert_eq!(run(SHA), Some(3));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "old");
        assert_eq!(run(&sha256_hex(b"new")), Some(0));
        assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    }

    #[test]
    fn a_path_cannot_break_out_of_the_windows_script() {
        let script = windows_swap_script(
            Path::new("/Users/O'Neil/lrgenius-server.exe"),
            Path::new("/tmp/x"),
            SHA,
        );
        assert!(script.contains("'/Users/O''Neil/lrgenius-server.exe'"));
        assert!(!script.contains('"'));
    }

    #[test]
    fn plugin_files_stay_inside_the_plugin_folder() {
        assert!(stays_inside("Init.lua"));
        assert!(stays_inside("sub/dir/File.lua"));
        assert!(!stays_inside(""));
        assert!(!stays_inside("../Other.lrdevplugin/Init.lua"));
        assert!(!stays_inside("sub/../../x"));
        assert!(!stays_inside("/etc/passwd"));
        assert!(!stays_inside("./Init.lua"));
    }

    #[test]
    fn sha256_hex_matches_known_vector() {
        // sha256("") — a standard test vector.
        assert_eq!(sha256_hex(b""), SHA);
    }
}
