use crate::settings::hidden_command;
use anyhow::{anyhow, ensure, Context, Result};
use eframe::egui;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use tempfile::{Builder, NamedTempFile};

const REPO: &str = "https://github.com/maecry/framesteer-vr";
const LATEST: &str = "https://api.github.com/repos/maecry/framesteer-vr/releases/latest";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_PACKAGE: u64 = 256 * 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
    digest: Option<String>,
}

#[derive(Clone)]
struct Update {
    version: String,
    name: String,
    url: String,
    size: u64,
    sha256: String,
}

enum State {
    Working(Receiver<Result<State>>),
    Current,
    Available(Update),
    Downloaded(PathBuf),
    Ready(NamedTempFile),
    Error(String),
}

pub(crate) struct Updates {
    install_dir: Option<PathBuf>,
    open: bool,
    state: State,
}

impl Updates {
    pub(crate) fn new(ctx: &egui::Context) -> Self {
        let install_dir = std::env::current_exe().ok().and_then(|exe| {
            let dir = exe.parent()?;
            dir.join("framesteer-install.ini")
                .is_file()
                .then(|| dir.to_owned())
        });
        let installed = install_dir.is_some();
        Self {
            install_dir,
            open: false,
            state: worker(ctx, move || check(installed)),
        }
    }

    pub(crate) fn button(&mut self, ui: &mut egui::Ui) {
        let label = match self.state {
            State::Available(_) | State::Ready(_) => "Update available",
            _ => "Updates",
        };
        if ui.button(label).clicked() {
            self.open = true;
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, can_install: bool) {
        if let State::Working(rx) = &self.state {
            match rx.try_recv() {
                Ok(result) => {
                    self.state = result.unwrap_or_else(|e| State::Error(format!("{e:#}")))
                }
                Err(TryRecvError::Disconnected) => {
                    self.state = State::Error("The update task stopped.".into())
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        let mut next = None;
        let mut installing = false;
        egui::Window::new("FrameSteer VR updates").collapsible(false).open(&mut self.open).show(ctx, |ui| {
            ui.label(format!("Current version {VERSION}"));
            match &self.state {
                State::Working(_) => { ui.spinner(); }
                State::Current => { ui.label("You have the latest stable version."); }
                State::Error(error) => { ui.label(error); }
                State::Downloaded(path) => {
                    ui.label(format!("Saved to {}. Extract it to a folder to use this version.", path.display()));
                }
                State::Available(update) => {
                    ui.label(format!("Version {} is available.", update.version));
                    let portable = self.install_dir.is_none();
                    let label = if portable { "Save portable ZIP…" } else { "Download installer" };
                    if ui.button(label).clicked() {
                        let destination = if portable {
                            rfd::FileDialog::new().set_file_name(&update.name).add_filter("ZIP", &["zip"]).save_file()
                        } else {
                            None
                        };
                        if !portable || destination.is_some() {
                            let update = update.clone();
                            next = Some(worker(ctx, move || download(update, destination)));
                        }
                    }
                }
                State::Ready(file) => {
                    ui.label("The verified installer is ready.");
                    if !can_install { ui.label("Save your project and finish recording or exporting before installing."); }
                    if ui.add_enabled(can_install, egui::Button::new("Close editor and install")).clicked() {
                        let result = self.install_dir.as_deref().ok_or_else(|| anyhow!("Installation directory unavailable"))
                            .and_then(|dir| launch_after_exit(file.path(), dir));
                        match result {
                            Ok(()) => installing = true,
                            Err(error) => next = Some(State::Error(format!("{error:#}"))),
                        }
                    }
                }
            }
            if !matches!(self.state, State::Working(_) | State::Ready(_)) && ui.button("Check again").clicked() {
                let installed = self.install_dir.is_some();
                next = Some(worker(ctx, move || check(installed)));
            }
            ui.hyperlink_to("GitHub releases", format!("{REPO}/releases"));
        });
        if installing {
            if let State::Ready(mut file) = std::mem::replace(&mut self.state, State::Current) {
                // The waiting installer process now owns cleanup.
                file.disable_cleanup(true);
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if let Some(state) = next {
            self.state = state;
        }
    }
}

fn worker(ctx: &egui::Context, run: impl FnOnce() -> Result<State> + Send + 'static) -> State {
    let (tx, rx) = mpsc::channel();
    let ctx = ctx.clone();
    match std::thread::Builder::new().spawn(move || {
        let _ = tx.send(run());
        ctx.request_repaint();
    }) {
        Ok(_) => State::Working(rx),
        Err(error) => State::Error(format!("Could not start update task: {error}")),
    }
}

fn stable_version(value: &str) -> Option<[u64; 3]> {
    let mut parts = value.split('.');
    let mut version = [0; 3];
    for field in &mut version {
        let part = parts.next()?;
        if !part.bytes().all(|b| b.is_ascii_digit()) || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        *field = part.parse().ok()?;
    }
    parts.next().is_none().then_some(version)
}

fn select_update(release: Release, installed: bool) -> Result<Option<Update>> {
    if release.draft || release.prerelease {
        return Ok(None);
    }
    let version = release
        .tag_name
        .strip_prefix('v')
        .ok_or_else(|| anyhow!("Invalid release tag"))?;
    let published = stable_version(version).ok_or_else(|| anyhow!("Invalid release version"))?;
    let current = stable_version(VERSION.split(['-', '+']).next().unwrap_or(VERSION))
        .ok_or_else(|| anyhow!("Invalid application version"))?;
    if published < current || (published == current && !VERSION.contains('-')) {
        return Ok(None);
    }
    let name = if installed {
        format!("FrameSteer-VR-Setup-{version}-x64.exe")
    } else {
        format!("FrameSteer-VR-{version}-windows-x64.zip")
    };
    let url = format!("{REPO}/releases/download/{}/{name}", release.tag_name);
    let asset = release
        .assets
        .into_iter()
        .find(|asset| asset.name == name && asset.browser_download_url == url)
        .ok_or_else(|| anyhow!("Version {version} has no matching Windows package."))?;
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| anyhow!("GitHub did not provide a valid SHA-256 digest."))?;
    ensure!(
        (1..=MAX_PACKAGE).contains(&asset.size),
        "Invalid update package size."
    );
    Ok(Some(Update {
        version: version.into(),
        name,
        url,
        size: asset.size,
        sha256: sha256.into(),
    }))
}

fn system_command(program: &str) -> Result<Command> {
    let root = std::env::var_os("SystemRoot")
        .ok_or_else(|| anyhow!("Windows system directory unavailable"))?;
    let path = PathBuf::from(root).join("System32").join(program);
    Ok(hidden_command(path))
}

fn curl() -> Result<Command> {
    let mut command = system_command("curl.exe")?;
    command.args([
        "-q",
        "--silent",
        "--show-error",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "10",
        "--user-agent",
        "FrameSteer-VR",
    ]);
    Ok(command)
}

fn check(installed: bool) -> Result<State> {
    let response = curl()?
        .args([
            "--max-time",
            "30",
            "--max-filesize",
            "1048576",
            "--header",
            "Accept: application/vnd.github+json",
            "--write-out",
            "\n%{http_code}",
            LATEST,
        ])
        .output()
        .context("Could not query GitHub releases")?;
    ensure!(
        response.status.success(),
        "GitHub update check failed: {}",
        String::from_utf8_lossy(&response.stderr).trim()
    );
    let response = std::str::from_utf8(&response.stdout)?;
    let (body, status) = response
        .rsplit_once('\n')
        .ok_or_else(|| anyhow!("GitHub did not return a status code"))?;
    if status == "404" {
        return Ok(State::Current);
    }
    ensure!(
        status == "200",
        "GitHub update check returned HTTP {status}."
    );
    Ok(select_update(serde_json::from_str(body)?, installed)?
        .map_or(State::Current, State::Available))
}

fn powershell(script: &str) -> Result<Command> {
    let mut command = system_command("WindowsPowerShell/v1.0/powershell.exe")?;
    // Use Windows PowerShell's own module paths even when launched from PowerShell 7.
    command
        .env_remove("PSModulePath")
        .args(["-NoProfile", "-NonInteractive", "-Command", script]);
    Ok(command)
}

fn download(update: Update, destination: Option<PathBuf>) -> Result<State> {
    let mut builder = Builder::new();
    builder
        .prefix("framesteer-update-")
        .suffix(if destination.is_some() {
            ".zip"
        } else {
            ".exe"
        });
    let file = match destination.as_deref().and_then(Path::parent) {
        Some(dir) => builder.tempfile_in(dir),
        None => builder.tempfile(),
    }?;
    let out = file.reopen()?;
    let response = curl()?
        .args([
            "--fail",
            "--location",
            "--max-time",
            "180",
            "--max-filesize",
        ])
        .arg(update.size.to_string())
        .arg(update.url)
        .stdout(Stdio::from(out.try_clone()?))
        .stderr(Stdio::piped())
        .output()
        .context("Could not download the Windows update")?;
    ensure!(
        response.status.success(),
        "Download failed: {}",
        String::from_utf8_lossy(&response.stderr).trim()
    );
    ensure!(
        out.metadata()?.len() == update.size,
        "The downloaded package has the wrong size."
    );
    out.sync_all()?;
    drop(out);
    verify_hash(file.path(), &update.sha256)?;
    if let Some(path) = destination {
        file.persist_noclobber(&path)
            .context("Could not save the ZIP. Choose a new file name if it already exists.")?;
        return Ok(State::Downloaded(path));
    }
    Ok(State::Ready(file))
}

fn verify_hash(path: &Path, expected: &str) -> Result<()> {
    let mut file = std::fs::File::open(path).context("Could not open the update package")?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).context("Could not read the update package")?;
    let digest = format!("{:x}", hash.finalize());
    ensure!(
        digest.eq_ignore_ascii_case(expected),
        "The update failed SHA-256 verification."
    );
    Ok(())
}

fn launch_after_exit(path: &Path, directory: &Path) -> Result<()> {
    let script = r#"
        $app = Get-Process -Id ([int]$env:FRAMESTEER_UPDATE_PID) -ErrorAction SilentlyContinue
        if ($app) { $app.WaitForExit() }
        $file = $env:FRAMESTEER_UPDATE_FILE
        try {
            $dir = '/DIR="' + $env:FRAMESTEER_UPDATE_DIR + '"'
            Start-Process -FilePath $file -ArgumentList $dir,'/NOCLOSEAPPLICATIONS','/NORESTART' -Wait -ErrorAction Stop
        } finally {
            Remove-Item -LiteralPath $file -ErrorAction SilentlyContinue
        }
    "#;
    powershell(script)?
        .env("FRAMESTEER_UPDATE_FILE", path)
        .env("FRAMESTEER_UPDATE_DIR", directory)
        .env("FRAMESTEER_UPDATE_PID", std::process::id().to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("Could not start the update installer")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_windows_package_contents() {
        let dir = Builder::new().prefix("FrameSteer test ").tempdir().unwrap();
        let path = dir.path().join("package test.zip");
        std::fs::write(&path, b"abc").unwrap();
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_hash(&path, digest).is_ok());
        std::fs::write(&path, b"abc!").unwrap();
        assert!(verify_hash(&path, digest).is_err());
    }

    #[test]
    fn selects_only_expected_stable_windows_assets() {
        let release = |name: &str, suffix: &str| Release {
            tag_name: "v9.1.10".into(),
            draft: false,
            prerelease: false,
            assets: vec![Asset {
                name: name.into(),
                browser_download_url: format!("{REPO}/releases/download/v9.1.10/{name}{suffix}"),
                size: 42,
                digest: Some(format!("sha256:{}", "a".repeat(64))),
            }],
        };
        let setup = "FrameSteer-VR-Setup-9.1.10-x64.exe";
        let portable = "FrameSteer-VR-9.1.10-windows-x64.zip";
        assert!(select_update(release(setup, ""), true).unwrap().is_some());
        assert!(select_update(release(portable, ""), false)
            .unwrap()
            .is_some());
        assert!(select_update(release(setup, ""), false).is_err());
        assert!(select_update(release(setup, "?unexpected"), true).is_err());
        let mut prerelease = release(setup, "");
        prerelease.prerelease = true;
        assert!(select_update(prerelease, true).unwrap().is_none());
        assert!(stable_version("1.0.10") > stable_version("1.0.9"));
    }
}
