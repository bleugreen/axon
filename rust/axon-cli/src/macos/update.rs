//! `axon update`: finding, downloading, verifying and placing a release.
//!
//! The menu runs this and shows what it prints under `--json`, one event to a line
//! (`schema/fixtures/update/events.jsonl`). It places a bundle and stops there. Registering it is
//! `axon daemon install`, run from the new bundle by the menu's `dev.axon.updater` job, or by hand.
//!
//! Every check comes before anything installed is touched, and each refuses the whole update.
//!
//! Shipped copies keep the checks they shipped with, so whatever [`verified_bundle`] requires has to
//! stay in every later release this version should be able to update to.

use super::{
    VERSION, axon_main_executable, enclosing_app, home, info, is_executable_file, is_inside,
    is_version, resolved_executable, shell_quoted, signature, supervision::CLI, version_of,
};
use axon_cli::{Failure, report};
use axon_core::exit_code;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::{CString, OsStr},
    fs::{self, File, TryLockError},
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::symlink},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

const LATEST_RELEASE: &str = "https://api.github.com/repos/bleugreen/axon/releases/latest";
/// Where to look instead, so that a release can be qualified before it is published. It skips no check.
const RELEASE_OVERRIDE: &str = "AXON_UPDATE_RELEASE_URL";
const CASK: &str = "axon";
const MENU: &str = "Contents/Library/Applications/Axon Menu.app";
const MENU_IDENTIFIER: &str = "com.bleugreen.axon.menu";
pub(super) const MARKER: &str = ".axon-install-complete";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Route {
    /// Homebrew installed this bundle, so `brew upgrade` replaces it.
    Homebrew,
    /// Axon downloads, verifies and replaces it.
    Direct,
}

#[derive(Debug, PartialEq, Serialize)]
#[serde(
    tag = "event",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Event {
    Checked {
        current_version: String,
        latest_version: String,
        update_available: bool,
        release_url: String,
        route: Route,
    },
    Downloading {
        version: String,
        fraction: f64,
    },
    Installing {
        version: String,
    },
    Installed {
        version: String,
        bundle_path: String,
    },
    /// The route is not the one asked for. Nothing was done.
    RouteChanged {
        route: Route,
    },
    Failed {
        message: String,
    },
}

type Emit<'a> = &'a mut dyn FnMut(Event) -> Result<(), Failure>;

#[derive(Debug, Default, PartialEq)]
struct Request {
    install: bool,
    json: bool,
    /// The version being replaced. The menu gives its own, because Homebrew can replace this program
    /// under a menu that is still running.
    current: Option<String>,
    /// The version and route the user agreed to.
    version: Option<String>,
    route: Option<Route>,
}

impl Request {
    fn parse(arguments: &[String]) -> Result<Self, Failure> {
        let mut request = Self {
            install: match arguments.first().map(String::as_str) {
                Some("check") => false,
                Some("install") => true,
                _ => return Err(Failure::usage("update requires check or install")),
            },
            ..Self::default()
        };
        let mut rest = arguments[1..].iter().map(String::as_str);
        while let Some(argument) = rest.next() {
            let mut value = |wanted: &str| {
                rest.next()
                    .map(str::to_owned)
                    .ok_or_else(|| Failure::usage(format!("update {argument} requires {wanted}")))
            };
            match argument {
                "--json" => request.json = true,
                "--current" => request.current = Some(value("a version")?),
                "--version" if request.install => request.version = Some(value("a version")?),
                "--route" if request.install => {
                    request.route = Some(match value("homebrew or direct")?.as_str() {
                        "homebrew" => Route::Homebrew,
                        "direct" => Route::Direct,
                        _ => {
                            return Err(Failure::usage(
                                "update --route requires homebrew or direct",
                            ));
                        }
                    });
                }
                _ => {
                    return Err(Failure::usage(format!(
                        "unexpected update argument: {argument}"
                    )));
                }
            }
        }
        Ok(request)
    }
}

pub(super) fn run(arguments: &[String]) -> i32 {
    // Before parsing, so that a caller reading events gets the refusal as one.
    let json = arguments.iter().any(|argument| argument == "--json");
    let mut emit = |event| say(&event, json);
    match Request::parse(arguments).and_then(|request| perform(&request, &mut emit)) {
        Ok(code) => code,
        Err(failure) => {
            if json {
                let _ = emit(Event::Failed {
                    message: failure.message.clone(),
                });
            }
            report("axon", Err::<String, _>(failure))
        }
    }
}

fn perform(request: &Request, emit: Emit) -> Result<i32, Failure> {
    let cli = resolved_executable()?;
    let app = enclosing_app(&cli)
        .filter(|app| axon_main_executable(app).is_some())
        .ok_or_else(|| {
            Failure::failed(format!(
                "axon update replaces the Axon.app around it, and {} is not inside Axon.app.",
                cli.display()
            ))
        })?;
    let updater = Updater {
        app: &app,
        link: home().join(".local/bin/axon"),
        releases: Releases::from_environment(),
        brew: Brew::locate(),
        verify_signature: &signature::verify,
    };
    let current = request
        .current
        .clone()
        .or_else(|| version_of(&app))
        .unwrap_or_else(|| VERSION.into());
    if !request.install {
        emit(updater.check(current)?)?;
        return Ok(exit_code::SUCCESS);
    }
    let _lock = lock(&home().join("Library/Application Support/Axon"))?;
    let last = updater.install(request, &current, emit)?;
    let code = match last {
        Event::RouteChanged { .. } => exit_code::FAILURE,
        _ => exit_code::SUCCESS,
    };
    // The new bundle is in place whether or not anyone is left to hear it.
    let _ = emit(last);
    Ok(code)
}

fn say(event: &Event, json: bool) -> Result<(), Failure> {
    let text = if json {
        Some(serde_json::to_string(event).expect("an event serializes"))
    } else {
        event.text()
    };
    let Some(text) = text else { return Ok(()) };
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "{text}")
        .and_then(|()| stdout.flush())
        .map_err(|error| Failure::failed(format!("The update stopped: could not report: {error}")))
}

impl Event {
    /// What a person at a terminal is told. Progress is only for the menu, which can redraw it.
    fn text(&self) -> Option<String> {
        Some(match self {
            Self::Checked {
                current_version,
                latest_version,
                update_available: true,
                release_url,
                ..
            } => format!(
                "Axon {latest_version} is available; this copy is {current_version}.\n{release_url}\n\
                 To install it, run:\n  axon update install"
            ),
            Self::Checked {
                latest_version,
                current_version,
                ..
            } => format!(
                "No newer release: the latest is {latest_version} and this copy is {current_version}."
            ),
            Self::Downloading { version, fraction } if *fraction == 0.0 => {
                format!("downloading {version}")
            }
            Self::Downloading { .. } => return None,
            Self::Installing { version } => format!("installing {version}"),
            Self::Installed {
                version,
                bundle_path,
            } => format!(
                "placed {version} at {bundle_path}\n\
                 The daemon and menu keep running the version before it until you run:\n  {} daemon install",
                shell_quoted(&format!("{bundle_path}/{CLI}"))
            ),
            Self::RouteChanged {
                route: Route::Homebrew,
            } => "Homebrew installed this copy, so it is not replaced directly. Nothing was done."
                .into(),
            Self::RouteChanged {
                route: Route::Direct,
            } => "Homebrew did not install this copy, so it cannot upgrade it. Nothing was done."
                .into(),
            Self::Failed { .. } => return None,
        })
    }
}

/// Held for as long as an install runs, so that a second one cannot start. The kernel lets go of it
/// when the process ends, however it ends.
fn lock(directory: &Path) -> Result<File, Failure> {
    let path = directory.join("update.lock");
    let failed =
        |error: io::Error| Failure::failed(format!("could not lock {}: {error}", path.display()));
    fs::create_dir_all(directory).map_err(failed)?;
    let file = File::create(&path).map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Failure::failed(
            "Another Axon update is already running. This one changed nothing.",
        )),
        Err(TryLockError::Error(error)) => Err(failed(error)),
    }
}

struct Updater<'a> {
    /// The Axon.app to replace.
    app: &'a Path,
    link: PathBuf,
    releases: Releases,
    brew: Option<Brew>,
    verify_signature: &'a dyn Fn(&Path) -> Result<(), Failure>,
}

impl Updater<'_> {
    fn check(&self, current: String) -> Result<Event, Failure> {
        let release = self.releases.latest()?;
        Ok(Event::Checked {
            update_available: is_newer(&release.version, &current),
            current_version: current,
            latest_version: release.version,
            release_url: release.page,
            route: self.route(),
        })
    }

    /// A cask that owns this bundle has to replace it. Doubt means the direct route, which verifies
    /// what it installs.
    fn route(&self) -> Route {
        match &self.brew {
            Some(brew) if brew.owns(self.app).unwrap_or(false) => Route::Homebrew,
            _ => Route::Direct,
        }
    }

    /// Returns the event that ends the install.
    fn install(&self, request: &Request, current: &str, emit: Emit) -> Result<Event, Failure> {
        let route = self.route();
        if request.route.is_some_and(|agreed| agreed != route) {
            return Ok(Event::RouteChanged { route });
        }
        let release = self.releases.latest()?;
        let version = release.version.clone();
        if let Some(agreed) = request
            .version
            .as_ref()
            .filter(|agreed| **agreed != version)
        {
            return Err(Failure::failed(format!(
                "The latest release is now {version}, not {agreed}. Nothing was installed; check for \
                 updates again."
            )));
        }
        if !is_newer(&version, current) {
            return Err(Failure::failed(format!(
                "The latest release, {version}, is not newer than {current}. Nothing was installed."
            )));
        }
        self.refuse_to_go_back(&version)?;
        let placed = match (route, &self.brew) {
            (Route::Homebrew, Some(brew)) => {
                emit(Event::Installing {
                    version: version.clone(),
                })?;
                brew.upgrade(self.app, &version)?;
                self.app.to_path_buf()
            }
            _ => self.replace(&release, emit)?,
        };
        Ok(Event::Installed {
            version,
            bundle_path: placed.display().to_string(),
        })
    }

    /// `current` is what the caller runs, and a menu can go on running after its bundle was replaced.
    /// So the bundle itself is asked too. The same version is let through: installing it again is how
    /// such a menu gets the jobs moved to it.
    fn refuse_to_go_back(&self, version: &str) -> Result<(), Failure> {
        match version_of(self.app).filter(|installed| is_newer(installed, version)) {
            Some(installed) => Err(Failure::failed(format!(
                "{} is already at {installed}, which is newer than {version}. Nothing was installed. \
                 To switch to it, run: {} daemon install",
                self.app.display(),
                shell_quoted(&self.app.join(CLI).display().to_string())
            ))),
            None => Ok(()),
        }
    }

    fn replace(&self, release: &Release, emit: Emit) -> Result<PathBuf, Failure> {
        let version = &release.version;
        let (Some(archive), Some(checksum)) = (&release.archive, &release.checksum) else {
            return Err(Failure::failed(format!(
                "Release {version} does not publish a macOS archive yet; try again shortly or install \
                 it by hand."
            )));
        };
        // Before the download: a user who is no administrator can run a copy in /Applications, but
        // cannot replace it.
        let parent = self.destination();
        if !is_writable(parent) {
            return Err(Failure::failed(format!(
                "{} is not writable by this user, so Axon {version} cannot be placed there. Nothing was \
                 installed. An administrator of this Mac can install it.",
                parent.display()
            )));
        }
        let work = tempfile::Builder::new()
            .prefix("axon-update-")
            .tempdir()
            .map_err(|error| Failure::failed(format!("could not make a folder: {error}")))?;
        let downloaded = work.path().join("Axon.zip");
        self.releases
            .download(archive, &downloaded, &mut |fraction| {
                emit(Event::Downloading {
                    version: version.clone(),
                    fraction,
                })
            })?;
        let expected = checksum_in(&self.releases.fetch(checksum)?)?;
        let actual = sha256(&downloaded)?;
        if actual != expected {
            return Err(Failure::failed(format!(
                "Checksum verification failed: expected {expected} but downloaded {actual}. Nothing \
                 was installed."
            )));
        }
        let extracted = work.path().join("extracted");
        // `ditto` made the archive, and restores a bundle's links and permissions faithfully.
        tool(
            Path::new("/usr/bin/ditto"),
            &[
                "-x".as_ref(),
                "-k".as_ref(),
                downloaded.as_os_str(),
                extracted.as_os_str(),
            ],
        )?;
        let bundle = verified_bundle(&extracted, version)?;
        (self.verify_signature)(&bundle)?;
        // The last moment a menu that has gone away can stop this.
        emit(Event::Installing {
            version: version.clone(),
        })?;
        self.place(&bundle, version)
    }

    // MARK: Placement

    /// `install.sh` puts each release in a folder named for its version and marks it complete. The
    /// marker is what tells that layout from a folder that happens to look like a version. A bundle
    /// anywhere else is replaced where it stands.
    fn versioned_root(&self) -> Option<&Path> {
        let directory = self.app.parent()?;
        let name = directory.file_name()?.to_str()?;
        (is_version(name) && directory.join(MARKER).exists())
            .then(|| directory.parent())
            .flatten()
    }

    /// The folder the update gets its place in.
    fn destination(&self) -> &Path {
        self.versioned_root()
            .or(self.app.parent())
            .unwrap_or(Path::new("/"))
    }

    fn place(&self, bundle: &Path, version: &str) -> Result<PathBuf, Failure> {
        let failed =
            |error: io::Error| Failure::failed(format!("The update could not be placed: {error}"));
        let root = self.versioned_root();
        let name = self.app.file_name().unwrap_or(OsStr::new("Axon.app"));
        // Beside the target, so that what follows is a rename on one volume.
        let staging = tempfile::Builder::new()
            .prefix(".axon-update-")
            .tempdir_in(self.destination())
            .map_err(failed)?;
        let (staged, target, placed) = match root {
            Some(root) => {
                let staged = staging.path().join(version);
                let target = root.join(version);
                fs::create_dir(&staged).map_err(failed)?;
                copy_bundle(bundle, &staged.join("Axon.app"))?;
                // Before the rename, so that the folder is complete from the moment it has its name.
                fs::write(staged.join(MARKER), format!("{version}\n")).map_err(failed)?;
                let placed = target.join("Axon.app");
                (staged, target, placed)
            }
            None => {
                let staged = staging.path().join(name);
                copy_bundle(bundle, &staged)?;
                (staged, self.app.to_path_buf(), self.app.to_path_buf())
            }
        };
        // Again, because the download can take long enough for something else to replace the bundle.
        self.refuse_to_go_back(version)?;
        swap_in(staging, &staged, &target, exchange)?;
        if let Some(root) = root {
            self.repoint_link(root, &placed.join(CLI));
        }
        Ok(placed)
    }

    /// Moves `~/.local/bin/axon`, which MCP clients run, to the new version. Only a link that already
    /// leads into this folder: any other belongs to something else.
    fn repoint_link(&self, root: &Path, cli: &Path) {
        let Some(directory) = self.link.parent() else {
            return;
        };
        let Ok(destination) = fs::read_link(&self.link) else {
            return;
        };
        if !is_inside(&directory.join(destination), root) {
            return;
        }
        let staged = directory.join(format!(".axon.{}", std::process::id()));
        let _ = fs::remove_file(&staged);
        if let Err(error) = symlink(cli, &staged).and_then(|()| fs::rename(&staged, &self.link)) {
            let _ = fs::remove_file(&staged);
            eprintln!(
                "axon: could not move {} to the new version: {error}",
                self.link.display()
            );
        }
    }
}

fn copy_bundle(from: &Path, to: &Path) -> Result<(), Failure> {
    tool(
        Path::new("/usr/bin/ditto"),
        &[from.as_os_str(), to.as_os_str()],
    )
}

fn is_writable(directory: &Path) -> bool {
    CString::new(directory.as_os_str().as_bytes()).is_ok_and(|path| {
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
    })
}

/// Exchanges `staged` for `target` and deletes `staging`, which then holds what was replaced. If the
/// replaced copy could not be put back after a failure, `staging` has the only one, and is kept.
fn swap_in(
    staging: tempfile::TempDir,
    staged: &Path,
    target: &Path,
    exchange: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<(), Failure> {
    let directory = staging.path().to_path_buf();
    if let Err(error) = exchange(staged, target) {
        let saved = set_aside(staged);
        let mut message = format!("The update could not be placed: {error}.");
        if fs::symlink_metadata(&saved).is_ok() {
            let _ = staging.keep();
            message += &format!(
                " The previous copy could not be put back either. It is safe at {}; move it to {}.",
                saved.display(),
                target.display()
            );
        }
        return Err(Failure::failed(message));
    }
    if let Err(error) = staging.close() {
        eprintln!(
            "axon: could not remove the replaced copy at {}: {error}",
            directory.display()
        );
    }
    Ok(())
}

/// Where the old copy waits while the new one takes its place, on volumes that cannot swap.
fn set_aside(new: &Path) -> PathBuf {
    new.with_file_name("previous")
}

/// Puts `new` at `target` in one step. What was at `target` is left beside or in place of `new`.
fn exchange(new: &Path, target: &Path) -> io::Result<()> {
    if fs::symlink_metadata(target).is_err() {
        return fs::rename(new, target);
    }
    let [from, to] = [new, target].map(|path| CString::new(path.as_os_str().as_bytes()));
    let (from, to) = (from?, to?);
    // SAFETY: both are NUL-terminated strings that outlive the call.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(libc::ENOTSUP) {
        return Err(error);
    }
    exchange_by_renaming(new, target)
}

/// For volumes that cannot swap, such as HFS+. The old copy goes back if the new one cannot take its
/// place.
fn exchange_by_renaming(new: &Path, target: &Path) -> io::Result<()> {
    let aside = set_aside(new);
    fs::rename(target, &aside)?;
    fs::rename(new, target).inspect_err(|_| {
        // When this fails too, `aside` still being there is what says so.
        let _ = fs::rename(&aside, target);
    })
}

// MARK: Releases

#[derive(Debug, PartialEq)]
struct Release {
    version: String,
    page: String,
    /// Absent while a release is still being published.
    archive: Option<Asset>,
    checksum: Option<Asset>,
}

#[derive(Debug, PartialEq)]
struct Asset {
    url: String,
    size: Option<u64>,
}

impl Release {
    fn read(answer: &[u8]) -> Option<Self> {
        let answer: Value = serde_json::from_slice(answer).ok()?;
        let tag = answer["tag_name"].as_str()?.trim();
        let version = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
        // It names a folder, so it has to look like a version.
        if !is_version(version) {
            return None;
        }
        let asset = |name: &str| {
            let assets = answer["assets"].as_array()?;
            let asset = assets.iter().find(|asset| asset["name"] == name)?;
            Some(Asset {
                url: asset["browser_download_url"].as_str()?.into(),
                size: asset["size"].as_u64(),
            })
        };
        let archive = format!("Axon-{version}-macos-aarch64.zip");
        Some(Self {
            version: version.into(),
            page: answer["html_url"].as_str().map_or_else(
                || format!("https://github.com/bleugreen/axon/releases/tag/{tag}"),
                Into::into,
            ),
            checksum: asset(&format!("{archive}.sha256")),
            archive: asset(&archive),
        })
    }
}

/// Compared number by number, so that 0.1.10 is newer than 0.1.2.
pub(super) fn is_newer(version: &str, than: &str) -> bool {
    let numbers = |version: &str| -> Vec<u64> {
        let mut numbers: Vec<u64> = version
            .trim_start_matches(['v', 'V'])
            .split('.')
            .map(|part| {
                let end = part
                    .find(|digit: char| !digit.is_ascii_digit())
                    .unwrap_or(part.len());
                part[..end].parse().unwrap_or(0)
            })
            .collect();
        while numbers.last() == Some(&0) {
            numbers.pop();
        }
        numbers
    };
    numbers(version) > numbers(than)
}

/// GitHub's releases, or the feed named by `AXON_UPDATE_RELEASE_URL`.
struct Releases {
    url: String,
    overridden: bool,
}

impl Releases {
    fn from_environment() -> Self {
        match env::var(RELEASE_OVERRIDE) {
            Ok(url) if !url.is_empty() => {
                eprintln!("axon: looking for releases at {url}, from {RELEASE_OVERRIDE}");
                Self {
                    url,
                    overridden: true,
                }
            }
            _ => Self {
                url: LATEST_RELEASE.into(),
                overridden: false,
            },
        }
    }

    fn latest(&self) -> Result<Release, Failure> {
        let answer = self.fetch(&Asset {
            url: self.url.clone(),
            size: None,
        })?;
        Release::read(&answer)
            .ok_or_else(|| Failure::failed("The update check did not find a release version."))
    }

    /// `curl` that ignores the user's own configuration, gives up on a server that goes quiet, and
    /// speaks only HTTPS, through redirects too. A qualification feed may be plain HTTP.
    fn curl(&self, longest: Duration) -> Command {
        let protocols = if self.overridden {
            "=http,https"
        } else {
            "=https"
        };
        let mut curl = Command::new("/usr/bin/curl");
        curl.args([
            "--disable",
            "--fail",
            "--location",
            "--silent",
            "--show-error",
        ])
        .args([
            "--globoff",
            "--proto",
            protocols,
            "--proto-redir",
            protocols,
        ])
        .args(["--connect-timeout", "30"])
        .args(["--speed-limit", "1", "--speed-time", "60"])
        .args(["--max-time", &longest.as_secs().to_string()])
        .args(["--user-agent", &format!("Axon/{VERSION}")])
        .args(["--header", "Cache-Control: no-cache"])
        .stdin(Stdio::null());
        if !self.overridden
            && let Some(proxy) = system_proxy()
        {
            curl.args(["--proxy", &proxy]);
        }
        curl
    }

    fn fetch(&self, asset: &Asset) -> Result<Vec<u8>, Failure> {
        let output = self
            .curl(Duration::from_secs(60))
            .args(["--url", &asset.url])
            .output()
            .map_err(|error| download_failed(&asset.url, &error.to_string()))?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(download_failed(
                &asset.url,
                &String::from_utf8_lossy(&output.stderr),
            ))
        }
    }

    /// Reports how much has arrived as it does. A report that fails ends the download.
    fn download(
        &self,
        asset: &Asset,
        to: &Path,
        progress: &mut dyn FnMut(f64) -> Result<(), Failure>,
    ) -> Result<(), Failure> {
        let failed = |error: io::Error| download_failed(&asset.url, &error.to_string());
        progress(0.0)?;
        let mut curl = self
            .curl(Duration::from_secs(60 * 60))
            .arg("--output")
            .arg(to)
            .args(["--url", &asset.url])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(failed)?;
        let mut percent = 0;
        let status = loop {
            if let Some(status) = curl.try_wait().map_err(failed)? {
                break status;
            }
            let arrived = fs::metadata(to).map_or(0, |file| file.len());
            let now = match asset.size {
                Some(size) if size > 0 => (arrived.saturating_mul(100) / size).min(99),
                _ => 0,
            };
            // Said again even when unchanged, because this is how a menu that has gone is noticed.
            percent = percent.max(now);
            if let Err(failure) = progress(percent.max(1) as f64 / 100.0) {
                let _ = curl.kill();
                let _ = curl.wait();
                return Err(failure);
            }
            thread::sleep(Duration::from_millis(250));
        };
        if !status.success() {
            let mut error = String::new();
            if let Some(mut stderr) = curl.stderr.take() {
                let _ = stderr.read_to_string(&mut error);
            }
            return Err(download_failed(&asset.url, &error));
        }
        progress(1.0)
    }
}

fn download_failed(url: &str, detail: &str) -> Failure {
    Failure::failed(format!("Could not download {url}: {}", detail.trim()))
}

/// The HTTPS proxy set in System Settings, which `curl` does not read. One already in the
/// environment is left to `curl`, and an automatic configuration file is not evaluated.
fn system_proxy() -> Option<String> {
    let named = ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"];
    if named.iter().any(|name| env::var_os(name).is_some()) {
        return None;
    }
    let output = Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()?;
    https_proxy(&String::from_utf8_lossy(&output.stdout))
}

fn https_proxy(settings: &str) -> Option<String> {
    let value = |key: &str| {
        settings.lines().find_map(|line| {
            let (name, value) = line.split_once(" : ")?;
            (name.trim() == key).then(|| value.trim())
        })
    };
    if value("HTTPSEnable") != Some("1") {
        return None;
    }
    let host = value("HTTPSProxy").filter(|host| !host.is_empty())?;
    Some(format!(
        "http://{host}:{}",
        value("HTTPSPort").unwrap_or("443")
    ))
}

// MARK: Verification

/// The digest a `shasum` file vouches for: the first word, as `install.sh` reads it.
fn checksum_in(sidecar: &[u8]) -> Result<String, Failure> {
    std::str::from_utf8(sidecar)
        .ok()
        .and_then(|text| text.split_whitespace().next())
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| {
            Failure::failed("The published checksum is malformed; nothing was installed.")
        })
}

fn sha256(path: &Path) -> Result<String, Failure> {
    let mut hasher = Sha256::new();
    File::open(path)
        .and_then(|mut file| io::copy(&mut file, &mut hasher))
        .map_err(|error| Failure::failed(format!("could not read the download: {error}")))?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// The Axon.app at the root of an extracted archive, once it holds everything an install needs: the
/// daemon macOS records permissions against, the CLI that registers it, and the menu registered beside
/// it, all at the release's version.
fn verified_bundle(extracted: &Path, version: &str) -> Result<PathBuf, Failure> {
    let unusable = |detail: &str| {
        Failure::failed(format!(
            "The downloaded archive is not a usable Axon release: {detail}. Nothing was installed."
        ))
    };
    let app = extracted.join("Axon.app");
    if !app.exists() {
        return Err(unusable("it has no Axon.app at its root"));
    }
    if axon_main_executable(&app).is_none() {
        return Err(unusable(
            "Axon.app does not declare Axon's identity and main executable",
        ));
    }
    if !is_executable_file(&app.join(CLI)) {
        return Err(unusable(&format!("it has no executable {CLI}")));
    }
    let found = version_of(&app).unwrap_or_default();
    if !has_menu(&app, &found) {
        return Err(unusable("it has no matching nested Axon Menu.app"));
    }
    if found != version {
        return Err(Failure::failed(format!(
            "The downloaded archive reports version {found}, not {version}. Nothing was installed."
        )));
    }
    Ok(app)
}

fn has_menu(app: &Path, version: &str) -> bool {
    let menu = app.join(MENU);
    let Some(info) = info(&menu) else {
        return false;
    };
    let value = |key: &str| info.get(key).and_then(|value| value.as_string());
    value("CFBundleIdentifier") == Some(MENU_IDENTIFIER)
        && !version.is_empty()
        && value("CFBundleShortVersionString") == Some(version)
        && value("CFBundleExecutable")
            .is_some_and(|name| is_executable_file(&menu.join("Contents/MacOS").join(name)))
}

/// Runs a system tool to completion. What it printed is the error when it fails.
pub(super) fn tool(program: &Path, arguments: &[&OsStr]) -> Result<(), Failure> {
    let failed =
        |detail: String| Failure::failed(format!("{} failed: {detail}", program.display()));
    let output = Command::new(program)
        .args(arguments)
        .output()
        .map_err(|error| failed(error.to_string()))?;
    if output.status.success() {
        return Ok(());
    }
    let text =
        [output.stdout, output.stderr].map(|text| String::from_utf8_lossy(&text).into_owned());
    Err(failed(format!(
        "{}: {}",
        output.status,
        text.join("\n").trim()
    )))
}

// MARK: Homebrew

struct Brew {
    program: PathBuf,
}

impl Brew {
    fn locate() -> Option<Self> {
        ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"]
            .map(PathBuf::from)
            .into_iter()
            .find(|program| is_executable_file(program))
            .map(|program| Self { program })
    }

    /// Whether `app` is the copy the cask put in place.
    ///
    /// An installed cask alone does not say so: its receipt can outlive its app, or describe another
    /// copy. Homebrew leaves a link to the app it moved at `<caskroom>/<cask>/<version>/<Name>.app`,
    /// and that is what this reads.
    fn owns(&self, app: &Path) -> Result<bool, Failure> {
        let caskroom = self.run(&["--caskroom"])?;
        let Ok(app) = fs::canonicalize(app) else {
            return Ok(false);
        };
        let entries = |directory: PathBuf| {
            fs::read_dir(directory)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
        };
        Ok(entries(Path::new(caskroom.trim()).join(CASK))
            .flat_map(entries)
            .any(|link| {
                link.extension().is_some_and(|extension| extension == "app")
                    && link.is_symlink()
                    && fs::canonicalize(&link).is_ok_and(|target| target == app)
            }))
    }

    /// `brew upgrade` exits 0 without installing anything when the tap lags the release or the receipt
    /// is already current, so the bundle itself is asked.
    fn upgrade(&self, app: &Path, version: &str) -> Result<(), Failure> {
        self.run(&["upgrade", "--cask", CASK])?;
        let found = version_of(app);
        if found.as_deref() == Some(version) {
            return Ok(());
        }
        Err(Failure::failed(format!(
            "Homebrew finished, but {} is at {} rather than {version}. Homebrew may not offer \
             {version} yet; run `brew update` and try again.",
            app.display(),
            found.as_deref().unwrap_or("an unreadable version"),
        )))
    }

    fn run(&self, arguments: &[&str]) -> Result<String, Failure> {
        let failed = |detail: &str| {
            Failure::failed(format!("brew {} failed: {detail}", arguments.join(" ")))
        };
        let path = env::var("PATH").unwrap_or_default();
        let output = Command::new(&self.program)
            .args(arguments)
            .env(
                "PATH",
                format!("/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:{path}"),
            )
            .stdin(Stdio::null())
            .output()
            .map_err(|error| failed(&error.to_string()))?;
        if !output.status.success() {
            let error = String::from_utf8_lossy(&output.stderr);
            return Err(failed(&format!("{}: {}", output.status, error.trim())));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::macos::BUNDLE_IDENTIFIER;
    use std::{
        collections::HashMap,
        io::{BufRead, BufReader},
        net::TcpListener,
        os::unix::fs::PermissionsExt,
        sync::{Arc, Mutex},
    };

    fn write_info(app: &Path, identifier: &str, executable: &str, version: &str) {
        let info = plist::Value::Dictionary(plist::Dictionary::from_iter([
            ("CFBundleIdentifier", identifier),
            ("CFBundleExecutable", executable),
            ("CFBundleShortVersionString", version),
        ]));
        fs::create_dir_all(app.join("Contents")).unwrap();
        info.to_file_xml(app.join("Contents/Info.plist")).unwrap();
    }

    fn write_program(path: &Path, script: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub(in crate::macos) fn make_bundle(app: &Path, version: &str) {
        write_info(app, BUNDLE_IDENTIFIER, "Axon", version);
        write_info(&app.join(MENU), MENU_IDENTIFIER, "AxonMenu", version);
        for program in ["Contents/MacOS/Axon", CLI] {
            write_program(&app.join(program), "exit 0");
        }
        write_program(&app.join(MENU).join("Contents/MacOS/AxonMenu"), "exit 0");
    }

    /// A release feed on this machine, and an installed 0.3.4 beside it.
    struct Fixture {
        root: tempfile::TempDir,
        port: u16,
        pages: Arc<Mutex<HashMap<String, Vec<u8>>>>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    impl Fixture {
        fn new() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let pages = Arc::<Mutex<HashMap<String, Vec<u8>>>>::default();
            let requests = Arc::<Mutex<Vec<String>>>::default();
            let port = listener.local_addr().unwrap().port();
            let (served, seen) = (Arc::clone(&pages), Arc::clone(&requests));
            thread::spawn(move || {
                while let Ok((mut stream, _)) = listener.accept() {
                    let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                    let line = lines.next().unwrap().unwrap();
                    while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
                    let path = line.split(' ').nth(1).unwrap().to_owned();
                    let (status, body) = match served.lock().unwrap().get(&path) {
                        Some(body) => ("200 OK", body.clone()),
                        None => ("404 Not Found", Vec::new()),
                    };
                    seen.lock().unwrap().push(path);
                    let head = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&body);
                }
            });
            let root = tempfile::tempdir().unwrap();
            let fixture = Self {
                root,
                port,
                pages,
                requests,
            };
            make_bundle(&fixture.app(), "0.3.4");
            fixture
        }

        fn path(&self, name: &str) -> PathBuf {
            // `/var` is a link, and the updater works with real paths.
            self.root.path().canonicalize().unwrap().join(name)
        }

        fn app(&self) -> PathBuf {
            self.path("Applications/Axon.app")
        }

        fn serve(&self, page: &str, body: impl Into<Vec<u8>>) {
            self.pages.lock().unwrap().insert(page.into(), body.into());
        }

        fn releases(&self) -> Releases {
            Releases {
                url: format!("http://127.0.0.1:{}/latest", self.port),
                overridden: true,
            }
        }

        /// Publishes `folder` as release `version`, packed as `scripts/package-app` packs it.
        fn publish_folder(&self, version: &str, folder: &Path) {
            let archive = self.path("release.zip");
            let packed = Command::new("/usr/bin/ditto")
                .args(["-c", "-k", "--norsrc", "--noextattr", "--keepParent"])
                .args([folder, &archive])
                .status()
                .unwrap();
            assert!(packed.success());
            let digest = sha256(&archive).unwrap();
            self.serve("/zip", fs::read(&archive).unwrap());
            self.serve("/sum", format!("{digest}  Axon.zip\n"));
            self.announce(version);
        }

        fn announce(&self, version: &str) {
            let name = format!("Axon-{version}-macos-aarch64.zip");
            let base = format!("http://127.0.0.1:{}", self.port);
            let release = serde_json::json!({
                "tag_name": format!("v{version}"), "html_url": "https://example.test/page",
                "assets": [
                    {"name": name, "browser_download_url": format!("{base}/zip"), "size": 1000},
                    {"name": format!("{name}.sha256"), "browser_download_url": format!("{base}/sum")},
                ],
            });
            self.serve("/latest", release.to_string());
        }

        /// A release bundle nobody has published yet.
        fn release(&self, version: &str) -> PathBuf {
            let app = self.path("stage/Axon.app");
            make_bundle(&app, version);
            app
        }

        fn publish(&self, version: &str) {
            self.publish_folder(version, &self.release(version));
        }

        fn updater<'a>(&self, app: &'a Path) -> Updater<'a> {
            Updater {
                app,
                link: self.path("bin/axon"),
                releases: self.releases(),
                brew: None,
                verify_signature: &|_| Ok(()),
            }
        }

        /// Installs over `app`, returning the events, the last included.
        fn install(&self, app: &Path) -> Result<Vec<Event>, Failure> {
            install(&self.updater(app), &Request::default(), "0.3.4")
        }

        #[track_caller]
        fn refuses(&self, expected: &str) {
            let failure = self.install(&self.app()).unwrap_err();
            assert!(failure.message.contains(expected), "{failure:?}");
            self.is_untouched();
        }

        #[track_caller]
        fn is_untouched(&self) {
            assert_eq!(version_of(&self.app()).as_deref(), Some("0.3.4"));
            assert_eq!(names(self.app().parent().unwrap()), ["Axon.app"]);
        }
    }

    fn install(updater: &Updater, request: &Request, current: &str) -> Result<Vec<Event>, Failure> {
        let mut events = Vec::new();
        let last = updater.install(request, current, &mut |event| {
            events.push(event);
            Ok(())
        })?;
        events.push(last);
        Ok(events)
    }

    fn names(directory: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    // MARK: Refusals

    #[test]
    fn a_wrong_or_malformed_checksum_is_refused() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        fixture.serve("/sum", format!("{}  Axon.zip\n", "b".repeat(64)));
        fixture.refuses("Checksum verification failed");
        fixture.serve("/sum", "not-a-digest  Axon.zip\n");
        fixture.refuses("checksum is malformed");
    }

    #[test]
    fn the_checksum_is_the_first_word_and_64_hex_digits() {
        let digest = "a".repeat(64);
        for good in [format!("{digest}  Axon.zip\n"), digest.to_uppercase()] {
            assert_eq!(checksum_in(good.as_bytes()), Ok(digest.clone()));
        }
        for bad in ["", "zz  Axon.zip", &digest[1..]] {
            assert!(checksum_in(bad.as_bytes()).is_err(), "{bad:?}");
        }
        assert!(checksum_in(&[0xff; 64]).is_err());
    }

    #[test]
    fn a_release_without_an_archive_for_macos_is_refused() {
        let fixture = Fixture::new();
        fixture.serve("/latest", r#"{"tag_name": "v0.3.5", "assets": []}"#);
        fixture.refuses("does not publish a macOS archive yet");
    }

    #[test]
    fn an_archive_whose_root_is_not_the_app_is_refused() {
        let fixture = Fixture::new();
        fixture.release("0.3.5");
        fixture.publish_folder("0.3.5", &fixture.path("stage"));
        fixture.refuses("no Axon.app at its root");
    }

    #[test]
    fn an_archive_of_another_version_is_refused_from_a_named_feed_too() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        fixture.announce("0.3.6");
        assert!(fixture.releases().overridden);
        fixture.refuses("reports version 0.3.5, not 0.3.6");
    }

    #[test]
    fn a_feed_with_nothing_newer_is_refused_from_a_named_feed_too() {
        let fixture = Fixture::new();
        assert!(fixture.releases().overridden);
        for version in ["0.3.4", "0.3.3"] {
            fixture.publish(version);
            fixture.refuses("is not newer than 0.3.4");
        }
        assert!(!fixture.requests.lock().unwrap().contains(&"/zip".into()));
    }

    #[test]
    fn a_release_missing_anything_an_install_needs_is_refused() {
        type Break = fn(&Path);
        const MAIN: &str = "Contents/MacOS/Axon";
        const MENU_MAIN: &str =
            "Contents/Library/Applications/Axon Menu.app/Contents/MacOS/AxonMenu";
        fn stand_in(app: &Path, program: &str) {
            fs::remove_file(app.join(program)).unwrap();
            fs::create_dir(app.join(program)).unwrap();
        }
        let cases: [(&str, Break); 11] = [
            ("identity and main executable", |app| {
                write_info(app, "com.example.axon", "Axon", "0.3.5");
            }),
            ("identity and main executable", |app| {
                fs::remove_file(app.join(MAIN)).unwrap();
            }),
            ("identity and main executable", |app| stand_in(app, MAIN)),
            (CLI, |app| fs::remove_file(app.join(CLI)).unwrap()),
            (CLI, |app| stand_in(app, CLI)),
            ("Axon Menu.app", |app| {
                fs::remove_dir_all(app.join(MENU)).unwrap();
            }),
            ("Axon Menu.app", |app| {
                write_info(&app.join(MENU), "com.example.menu", "AxonMenu", "0.3.5");
            }),
            ("Axon Menu.app", |app| {
                write_info(&app.join(MENU), MENU_IDENTIFIER, "AxonMenu", "0.3.4");
            }),
            ("Axon Menu.app", |app| {
                fs::remove_file(app.join(MENU_MAIN)).unwrap();
            }),
            ("Axon Menu.app", |app| stand_in(app, MENU_MAIN)),
            ("Axon Menu.app", |app| {
                fs::set_permissions(app.join(MENU_MAIN), fs::Permissions::from_mode(0o644))
                    .unwrap();
            }),
        ];
        for (index, (expected, break_it)) in cases.into_iter().enumerate() {
            let fixture = Fixture::new();
            let app = fixture.release("0.3.5");
            verified_bundle(app.parent().unwrap(), "0.3.5").unwrap();
            break_it(&app);
            fixture.publish_folder("0.3.5", &app);
            println!("case {index}");
            fixture.refuses(expected);
        }
    }

    #[test]
    fn a_refused_signature_stops_before_anything_is_placed() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let app = fixture.app();
        let updater = Updater {
            verify_signature: &signature::verify,
            ..fixture.updater(&app)
        };
        let failure = install(&updater, &Request::default(), "0.3.4").unwrap_err();
        assert!(failure.message.contains("Developer ID"), "{failure:?}");
        fixture.is_untouched();
    }

    #[test]
    fn a_folder_this_user_cannot_write_is_refused_before_the_download() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let applications = fixture.path("Applications");
        let before = fixture.path("before");
        copy_bundle(&applications, &before).unwrap();
        fs::set_permissions(&applications, fs::Permissions::from_mode(0o555)).unwrap();
        fixture.refuses(&format!(
            "{} is not writable by this user, so Axon 0.3.5 cannot be placed there. Nothing was installed.",
            applications.display()
        ));
        fs::set_permissions(&applications, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!fixture.requests.lock().unwrap().contains(&"/zip".into()));
        tool(
            Path::new("/usr/bin/diff"),
            &["-r".as_ref(), before.as_os_str(), applications.as_os_str()],
        )
        .unwrap();
    }

    #[test]
    fn a_release_that_changed_since_the_user_agreed_is_refused() {
        let fixture = Fixture::new();
        fixture.publish("0.3.6");
        let request = Request {
            version: Some("0.3.5".into()),
            ..Request::default()
        };
        let failure = install(&fixture.updater(&fixture.app()), &request, "0.3.4").unwrap_err();
        assert!(failure.message.contains("now 0.3.6, not 0.3.5"));
        fixture.is_untouched();
    }

    #[test]
    fn a_menu_that_goes_away_stops_the_update_before_anything_is_placed() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let gone = || Err(Failure::failed("gone"));
        for last in ["downloading", "installing"] {
            let app = fixture.app();
            let result = fixture.updater(&app).install(
                &Request::default(),
                "0.3.4",
                &mut |event| match event {
                    Event::Downloading { fraction, .. } if last == "downloading" => {
                        if fraction > 0.0 { gone() } else { Ok(()) }
                    }
                    Event::Installing { .. } => gone(),
                    _ => Ok(()),
                },
            );
            assert_eq!(result.unwrap_err().message, "gone");
            fixture.is_untouched();
        }
    }

    #[test]
    fn a_second_install_is_refused_while_one_runs() {
        let root = tempfile::tempdir().unwrap();
        let first = lock(root.path()).unwrap();
        let refused = lock(root.path()).unwrap_err();
        assert!(refused.message.contains("already running"), "{refused:?}");
        drop(first);
        lock(root.path()).unwrap();
    }

    // MARK: Fetching

    #[test]
    fn only_a_named_feed_may_be_plain_http() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let published = Releases {
            overridden: false,
            ..fixture.releases()
        };
        assert!(published.latest().is_err());
        assert!(fixture.requests.lock().unwrap().is_empty());
        assert!(fixture.releases().latest().is_ok());

        let arguments = |releases: &Releases| -> Vec<String> {
            releases
                .curl(Duration::from_secs(60))
                .get_args()
                .map(|argument| argument.to_str().unwrap().into())
                .collect()
        };
        let published = arguments(&published);
        for pair in [
            ["--proto", "=https"],
            ["--proto-redir", "=https"],
            ["--max-time", "60"],
        ] {
            assert!(published.windows(2).any(|two| two == pair), "{pair:?}");
        }
        assert!(published.contains(&"--fail".into()));
        assert!(arguments(&fixture.releases()).contains(&"--fail".into()));
    }

    #[test]
    fn a_missing_page_is_an_error_that_names_it() {
        let fixture = Fixture::new();
        let failure = fixture.releases().latest().unwrap_err();
        assert!(failure.message.contains("/latest"), "{failure:?}");
        assert!(failure.message.contains("404"), "{failure:?}");
    }

    #[test]
    fn a_release_is_read_by_its_tag_and_the_archive_name() {
        let read = |tag: &str| Release::read(format!(r#"{{"tag_name": "{tag}"}}"#).as_bytes());
        let release = read("v0.3.6").unwrap();
        assert_eq!(release.version, "0.3.6");
        assert_eq!(
            release.page,
            "https://github.com/bleugreen/axon/releases/tag/v0.3.6"
        );
        assert_eq!(release.archive, None);
        assert_eq!(read("0.3.6").unwrap().version, "0.3.6");
        for bad in ["", "v", "latest", "v1/../../x.y"] {
            assert_eq!(read(bad), None, "{bad:?}");
        }
        assert_eq!(Release::read(br#"{"message": "Not Found"}"#), None);
    }

    #[test]
    fn versions_compare_by_number() {
        for (left, right, newer) in [
            ("0.1.10", "0.1.2", true),
            ("v0.2.0", "0.1.9", true),
            ("0.1.1", "0.1.1", false),
            ("0.1.1", "0.1.2", false),
            ("1.0", "1.0.0", false),
            ("1.0.0-rc.1", "0.9.0", true),
        ] {
            assert_eq!(is_newer(left, right), newer, "{left} {right}");
        }
    }

    #[test]
    fn the_system_proxy_is_used_only_when_it_is_on() {
        let settings = |on: u8| {
            format!(
                "<dictionary> {{\n  HTTPSEnable : {on}\n  HTTPSPort : 3128\n  HTTPSProxy : proxy.test\n}}"
            )
        };
        assert_eq!(
            https_proxy(&settings(1)).as_deref(),
            Some("http://proxy.test:3128")
        );
        assert_eq!(https_proxy(&settings(0)), None);
        assert_eq!(https_proxy("<dictionary> {\n}"), None);
    }

    // MARK: Placement

    #[test]
    fn a_bundle_at_a_fixed_place_is_replaced_there() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let app = fixture.app();
        fs::write(app.join("Contents/old"), "").unwrap();
        let events = fixture.install(&app).unwrap();
        assert_eq!(
            events.first(),
            Some(&Event::Downloading {
                version: "0.3.5".into(),
                fraction: 0.0
            })
        );
        assert_eq!(
            events[events.len() - 3..],
            [
                Event::Downloading {
                    version: "0.3.5".into(),
                    fraction: 1.0
                },
                Event::Installing {
                    version: "0.3.5".into()
                },
                Event::Installed {
                    version: "0.3.5".into(),
                    bundle_path: app.display().to_string()
                },
            ]
        );
        verified_bundle(app.parent().unwrap(), "0.3.5").unwrap();
        assert!(!app.join("Contents/old").exists());
        assert_eq!(names(app.parent().unwrap()), ["Axon.app"]);
    }

    #[test]
    fn a_versioned_install_gets_a_complete_folder_beside_it_and_its_link_follows() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let root = fixture.path("axon");
        let app = root.join("0.3.4/Axon.app");
        make_bundle(&app, "0.3.4");
        fs::write(root.join("0.3.4").join(MARKER), "0.3.4\n").unwrap();
        let link = fixture.path("bin/axon");
        fs::create_dir(link.parent().unwrap()).unwrap();
        symlink(app.join(CLI), &link).unwrap();

        let placed = root.join("0.3.5/Axon.app");
        // The second time, the folder is already there and is replaced whole.
        for _ in 0..2 {
            fixture.install(&app).unwrap();
            assert_eq!(version_of(&placed).as_deref(), Some("0.3.5"));
            assert_eq!(
                fs::read_to_string(root.join("0.3.5").join(MARKER)).unwrap(),
                "0.3.5\n"
            );
            assert_eq!(version_of(&app).as_deref(), Some("0.3.4"));
            assert_eq!(names(&root), ["0.3.4", "0.3.5"]);
            assert_eq!(fs::read_link(&link).unwrap(), placed.join(CLI));
            assert_eq!(names(link.parent().unwrap()), ["axon"]);
        }
    }

    #[test]
    fn a_link_to_anything_else_is_left_alone() {
        let fixture = Fixture::new();
        let root = fixture.path("axon");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir(fixture.path("bin")).unwrap();
        let app = fixture.app();
        let updater = fixture.updater(&app);
        let elsewhere = app.join(CLI);
        symlink(&elsewhere, &updater.link).unwrap();
        updater.repoint_link(&root, &root.join("0.3.5/Axon.app").join(CLI));
        assert_eq!(fs::read_link(&updater.link).unwrap(), elsewhere);
        fs::remove_file(&updater.link).unwrap();
        updater.repoint_link(&root, &root.join("0.3.5/Axon.app").join(CLI));
        assert!(!updater.link.is_symlink(), "none is made where none was");
    }

    #[test]
    fn only_a_marked_version_folder_is_a_versioned_install() {
        let fixture = Fixture::new();
        for (name, marked, versioned) in [
            ("0.3.4", true, true),
            ("1.0.0-rc.1", true, true),
            ("0.3.9", false, false),
            ("current", true, false),
            ("v0.3.4", true, false),
        ] {
            let directory = fixture.path("axon").join(name);
            fs::create_dir_all(&directory).unwrap();
            if marked {
                fs::write(directory.join(MARKER), "").unwrap();
            }
            let app = directory.join("Axon.app");
            assert_eq!(
                fixture.updater(&app).versioned_root().is_some(),
                versioned,
                "{name}"
            );
        }
    }

    #[test]
    fn an_exchange_keeps_the_old_copy_and_puts_it_back_on_failure() {
        for exchange in [exchange, exchange_by_renaming] {
            let root = tempfile::tempdir().unwrap();
            let [new, target] = ["new", "target"].map(|name| root.path().join(name));
            for path in [&new, &target] {
                fs::create_dir(path).unwrap();
                fs::write(path.join("is"), path.file_name().unwrap().as_bytes()).unwrap();
            }
            exchange(&new, &target).unwrap();
            assert_eq!(fs::read_to_string(target.join("is")).unwrap(), "new");
            let old = [new.clone(), set_aside(&new)]
                .into_iter()
                .find(|path| path.exists())
                .unwrap();
            assert_eq!(fs::read_to_string(old.join("is")).unwrap(), "target");

            fs::remove_dir_all(&old).unwrap();
            assert!(exchange(&new, &target).is_err());
            assert_eq!(fs::read_to_string(target.join("is")).unwrap(), "new");
            assert!(!set_aside(&new).exists());
        }
    }

    #[test]
    fn an_old_copy_that_cannot_be_put_back_is_kept_and_its_place_reported() {
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("Axon.app");
        make_bundle(&target, "0.3.4");
        let staging = tempfile::tempdir_in(root.path()).unwrap();
        let staged = staging.path().join("Axon.app");
        make_bundle(&staged, "0.3.5");
        // Another installer takes the place while it is empty, so neither copy can have it.
        let failure = swap_in(staging, &staged, &target, |new, target| {
            fs::rename(target, set_aside(new))?;
            fs::create_dir(target)?;
            fs::write(target.join("theirs"), "")?;
            fs::rename(new, target).inspect_err(|_| {
                assert!(fs::rename(set_aside(new), target).is_err());
            })
        })
        .unwrap_err();
        let saved = set_aside(&staged);
        assert_eq!(version_of(&saved).as_deref(), Some("0.3.4"));
        assert!(
            failure.message.contains(&saved.display().to_string()),
            "{failure:?}"
        );
        assert!(target.join("theirs").exists());
    }

    #[test]
    fn a_menu_older_than_its_own_bundle_cannot_take_it_back() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let app = fixture.app();
        make_bundle(&app, "0.3.6");
        let failure = fixture.install(&app).unwrap_err();
        assert!(
            failure.message.contains("already at 0.3.6"),
            "{failure:?}"
        );
        assert!(!fixture.requests.lock().unwrap().contains(&"/zip".into()));

        // Replaced by something else while the archive was on its way.
        make_bundle(&app, "0.3.4");
        let failure = fixture
            .updater(&app)
            .install(&Request::default(), "0.3.4", &mut |event| {
                if matches!(event, Event::Installing { .. }) {
                    make_bundle(&app, "0.3.6");
                }
                Ok(())
            })
            .unwrap_err();
        assert!(
            failure.message.contains("already at 0.3.6"),
            "{failure:?}"
        );
        assert_eq!(version_of(&app).as_deref(), Some("0.3.6"));
        assert_eq!(names(app.parent().unwrap()), ["Axon.app"]);

        // The same version is installed again, so that its menu can move the jobs to it.
        make_bundle(&app, "0.3.5");
        fixture.install(&app).unwrap();
    }

    // MARK: Homebrew

    impl Fixture {
        /// A `brew` whose Caskroom is in the fixture, and which runs `upgrade` when asked to upgrade.
        fn brew(&self, upgrade: &str) -> Option<Brew> {
            let program = self.path("brew");
            write_program(
                &program,
                &format!(
                    "case \"$*\" in\n--caskroom) echo '{}' ;;\n'upgrade --cask axon') {upgrade} ;;\n*) exit 9 ;;\nesac",
                    self.path("Caskroom").display()
                ),
            );
            Some(Brew { program })
        }

        fn receipt(&self, version: &str, app: Option<&Path>) {
            let staged = self.path("Caskroom/axon").join(version);
            fs::create_dir_all(&staged).unwrap();
            if let Some(app) = app {
                symlink(app, staged.join("Axon.app")).unwrap();
            }
        }
    }

    #[test]
    fn the_cask_owns_only_the_bundle_its_receipt_links_to() {
        let fixture = Fixture::new();
        let app = fixture.app();
        let brew = fixture.brew("exit 9").unwrap();
        assert_eq!(brew.owns(&app), Ok(false), "no receipt");
        fixture.receipt("0.3.3", None);
        assert_eq!(brew.owns(&app), Ok(false), "a receipt without its link");

        let elsewhere = fixture.path("elsewhere/Axon.app");
        make_bundle(&elsewhere, "0.3.4");
        fixture.receipt("0.3.4", Some(&app));
        assert_eq!(brew.owns(&app), Ok(true));
        assert_eq!(brew.owns(&elsewhere), Ok(false));

        // Either side may be spelled through a link.
        let alias = fixture.path("alias");
        symlink(app.parent().unwrap(), &alias).unwrap();
        assert_eq!(brew.owns(&alias.join("Axon.app")), Ok(true));
        fs::remove_dir_all(fixture.path("Caskroom")).unwrap();
        fixture.receipt("0.3.4", Some(&alias.join("Axon.app")));
        assert_eq!(brew.owns(&app), Ok(true));
    }

    #[test]
    fn a_brew_that_fails_means_the_direct_route() {
        let fixture = Fixture::new();
        let app = fixture.app();
        fixture.receipt("0.3.4", Some(&app));
        let mut updater = fixture.updater(&app);
        assert_eq!(updater.route(), Route::Direct);
        updater.brew = fixture.brew("exit 9");
        assert_eq!(updater.route(), Route::Homebrew);
        write_program(&fixture.path("brew"), "echo broken >&2; exit 1");
        assert_eq!(updater.route(), Route::Direct);
    }

    #[test]
    fn homebrew_upgrades_its_own_copy_and_the_result_is_checked() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let app = fixture.app();
        fixture.receipt("0.3.4", Some(&app));
        let run = |upgrade: &str| {
            let updater = Updater {
                brew: fixture.brew(upgrade),
                ..fixture.updater(&app)
            };
            let request = Request {
                route: Some(Route::Homebrew),
                ..Request::default()
            };
            install(&updater, &request, "0.3.4")
        };
        let unchanged = run("exit 0").unwrap_err();
        assert!(
            unchanged.message.contains("is at 0.3.4 rather than 0.3.5"),
            "{unchanged:?}"
        );
        let failed = run("echo permission denied >&2; exit 1").unwrap_err();
        assert!(failed.message.contains("permission denied"), "{failed:?}");

        let release = fixture.path("stage/Axon.app");
        let copy = format!("/usr/bin/ditto '{}' '{}'", release.display(), app.display());
        assert_eq!(
            run(&copy).unwrap(),
            [
                Event::Installing {
                    version: "0.3.5".into()
                },
                Event::Installed {
                    version: "0.3.5".into(),
                    bundle_path: app.display().to_string()
                },
            ]
        );
        assert!(!fixture.requests.lock().unwrap().contains(&"/zip".into()));
    }

    #[test]
    fn a_route_the_user_did_not_agree_to_does_nothing() {
        let fixture = Fixture::new();
        fixture.publish("0.3.5");
        let app = fixture.app();
        for (agreed, owned) in [(Route::Homebrew, false), (Route::Direct, true)] {
            if owned {
                fixture.receipt("0.3.4", Some(&app));
            }
            let updater = Updater {
                brew: fixture.brew("exit 9"),
                ..fixture.updater(&app)
            };
            let request = Request {
                route: Some(agreed),
                ..Request::default()
            };
            let route = updater.route();
            assert_ne!(route, agreed);
            assert_eq!(
                install(&updater, &request, "0.3.4").unwrap(),
                [Event::RouteChanged { route }]
            );
            fixture.is_untouched();
        }
        assert!(fixture.requests.lock().unwrap().is_empty());
    }

    // MARK: What it says

    /// `Tests/AxonMenuAppTests/UpdateCommandTests.swift` reads the same lines.
    #[test]
    fn events_are_the_lines_the_menu_reads() {
        let version = || String::from("0.5.1");
        let events = [
            Event::Checked {
                current_version: "0.5.0".into(),
                latest_version: version(),
                update_available: true,
                release_url: "https://github.com/bleugreen/axon/releases/tag/v0.5.1".into(),
                route: Route::Direct,
            },
            Event::Downloading {
                version: version(),
                fraction: 0.42,
            },
            Event::Installing { version: version() },
            Event::Installed {
                version: version(),
                bundle_path: "/Applications/Axon.app".into(),
            },
            Event::RouteChanged {
                route: Route::Homebrew,
            },
            Event::Failed {
                message: "Checksum verification failed.".into(),
            },
        ];
        let lines: String = events
            .iter()
            .map(|event| serde_json::to_string(event).unwrap() + "\n")
            .collect();
        let fixture = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../schema/fixtures/update/events.jsonl"
        );
        assert_eq!(lines, fs::read_to_string(fixture).unwrap());
    }

    #[test]
    fn a_terminal_install_ends_with_the_command_to_run_next() {
        let last = |path: &str| {
            let event = Event::Installed {
                version: "0.5.1".into(),
                bundle_path: path.into(),
            };
            let text = event.text().unwrap();
            text.lines().last().unwrap().trim().to_owned()
        };
        assert_eq!(
            last("/Applications/Axon.app"),
            "/Applications/Axon.app/Contents/Resources/bin/axon daemon install"
        );
        assert_eq!(
            last("/Volumes/My Mac/Axon.app"),
            "'/Volumes/My Mac/Axon.app/Contents/Resources/bin/axon' daemon install"
        );
    }

    #[test]
    fn arguments_are_the_ones_each_verb_takes() {
        let parse = |line: &str| {
            Request::parse(
                &line
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(
            parse("install --current 0.5.0 --version 0.5.1 --route homebrew --json"),
            Ok(Request {
                install: true,
                json: true,
                current: Some("0.5.0".into()),
                version: Some("0.5.1".into()),
                route: Some(Route::Homebrew),
            })
        );
        for bad in [
            "",
            "now",
            "check --version 0.5.1",
            "install --route",
            "install --route app-store",
        ] {
            assert_eq!(parse(bad).unwrap_err().code, exit_code::USAGE, "{bad:?}");
        }
    }
}
