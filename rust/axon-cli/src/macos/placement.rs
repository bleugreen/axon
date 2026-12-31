//! Where Axon lives on this Mac, and putting a bundle there.
//!
//! `install.sh` and `axon update` keep one Axon at `~/Applications/Axon.app` and replace it in place.
//! macOS records which apps may capture the screen by path for a bundle outside /Applications, so a new
//! path for each release raised its screen-capture alert at each update. Releases up to 0.5.0 made a
//! folder per version under `~/.local/lib/axon`, and `daemon install` moves an install out of one.

use super::{
    BUNDLE_IDENTIFIER, info, is_finished_install, is_inside, shell_quoted,
    supervision::CLI,
    update::{Brew, is_newer, tool},
    version_of,
};
use axon_cli::Failure;
use std::{
    ffi::{CString, OsStr},
    fs::{self, File, TryLockError},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
};

/// In each finished version folder, beside its Axon.app.
pub(super) const MARKER: &str = ".axon-install-complete";

/// The one place Axon is installed to.
pub(super) fn fixed_app(home: &Path) -> PathBuf {
    home.join("Applications/Axon.app")
}

/// Where the version folders are.
pub(super) fn versions(home: &Path) -> PathBuf {
    home.join(".local/lib/axon")
}

/// What people and MCP clients run.
pub(super) fn link(home: &Path) -> PathBuf {
    home.join(".local/bin/axon")
}

/// Whether `app` is the bundle at the fixed place itself, not one that a link there leads to.
pub(super) fn is_fixed(app: &Path, home: &Path) -> bool {
    let fixed = fixed_app(home);
    let folder = fixed.parent().and_then(|parent| parent.canonicalize().ok());
    match (folder, fixed.file_name(), app.canonicalize()) {
        (Some(folder), Some(name), Ok(app)) => folder.join(name) == app,
        _ => false,
    }
}

/// Whether `app` is in a finished version folder of Axon's. The marker is what tells one from a folder
/// that happens to look like a version.
pub(super) fn is_versioned(app: &Path, home: &Path) -> bool {
    app.parent().is_some_and(|folder| {
        is_finished_install(folder)
            && match (
                folder.parent().map(Path::canonicalize),
                versions(home).canonicalize(),
            ) {
                (Some(Ok(parent)), Ok(versions)) => parent == versions,
                _ => false,
            }
    })
}

/// Unlocks when dropped. Closing the file is not enough: a child that another thread is starting holds a
/// copy of the descriptor until it execs, and the lock with it.
#[derive(Debug)]
pub(super) struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// Held while anything is placed or cleaned up, so that two updates cannot undo each other. 0.5.0 holds
/// the same file while it places a version folder and moves the link into it. The kernel lets go of it
/// when the process ends, however it ends.
pub(super) fn lock(home: &Path) -> Result<Lock, Failure> {
    let directory = home.join("Library/Application Support/Axon");
    let path = directory.join("update.lock");
    let failed =
        |error: io::Error| Failure::failed(format!("could not lock {}: {error}", path.display()));
    fs::create_dir_all(&directory).map_err(failed)?;
    let file = File::create(&path).map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(Lock(file)),
        Err(TryLockError::WouldBlock) => {
            Err(Failure::failed("Another Axon update is already running."))
        }
        Err(TryLockError::Error(error)) => Err(failed(error)),
    }
}

// MARK: Refusals

/// A menu can go on running after its bundle was replaced, so the bundle itself is asked. The same
/// version is let through: installing it again is how such a menu gets the jobs moved to it.
pub(super) fn refuse_newer(target: &Path, version: &str) -> Result<(), Failure> {
    match version_of(target).filter(|installed| is_newer(installed, version)) {
        Some(installed) => Err(Failure::failed(format!(
            "{} is already at {installed}, which is newer than {version}. To switch to it, run \
             `{} daemon install`.",
            target.display(),
            shell_quoted(&target.join(CLI).display().to_string())
        ))),
        None => Ok(()),
    }
}

/// Whether Axon `version` may take the place at `target`. A damaged Axon there may be replaced.
pub(super) fn refuse(target: &Path, version: &str, brew: Option<&Brew>) -> Result<(), Failure> {
    let refused = |why: String| Err(Failure::failed(why));
    let place = target.display();
    match fs::symlink_metadata(target) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return refused(format!("{place} could not be read: {error}.")),
        Ok(found) if found.is_symlink() => {
            return refused(format!(
                "{place} is a link, not Axon itself. Move it away, then try again."
            ));
        }
        Ok(_) => {
            let identifier = info(target).and_then(|info| {
                Some(info.get("CFBundleIdentifier")?.as_string()? == BUNDLE_IDENTIFIER)
            });
            if identifier != Some(true) {
                return refused(format!(
                    "{place} is not Axon. Move it away, then try again."
                ));
            }
            refuse_newer(target, version)?;
            if brew.is_some_and(|brew| brew.owns(target).unwrap_or(false)) {
                return refused(format!(
                    "Homebrew installed {place}, so only Homebrew replaces it: run \
                     `brew upgrade --cask axon`."
                ));
            }
        }
    }
    let parent = target.parent().unwrap_or(Path::new("/"));
    // A folder that is not there yet is made, so the one around it has to allow that.
    let folder = match fs::symlink_metadata(parent) {
        Err(_) => parent.parent().unwrap_or(parent),
        Ok(_) => parent,
    };
    if !folder.is_dir() || !is_writable(folder) {
        return refused(format!(
            "{} is not writable by this user, so Axon {version} cannot be placed there. An \
             administrator of this Mac can install it.",
            folder.display()
        ));
    }
    Ok(())
}

fn is_writable(directory: &Path) -> bool {
    CString::new(directory.as_os_str().as_bytes()).is_ok_and(|path| {
        // SAFETY: `path` is a NUL-terminated string that outlives the call.
        unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
    })
}

// MARK: Placing

/// Puts a copy of `bundle` at `target` in one step, making the folder around it when there is none.
pub(super) fn place(
    bundle: &Path,
    target: &Path,
    version: &str,
    brew: Option<&Brew>,
) -> Result<(), Failure> {
    let failed =
        |error: io::Error| Failure::failed(format!("Axon {version} could not be placed: {error}."));
    refuse(target, version, brew)?;
    let folder = target.parent().unwrap_or(Path::new("/"));
    let made = fs::symlink_metadata(folder).is_err();
    let placed = (|| {
        if made {
            fs::create_dir(folder).map_err(failed)?;
            // Whatever the umask of the process that got here first.
            fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).map_err(failed)?;
        }
        // Beside the target, so that what follows is a rename on one volume.
        let staging = tempfile::Builder::new()
            .prefix(".axon-update-")
            .tempdir_in(folder)
            .map_err(failed)?;
        let staged = staging
            .path()
            .join(target.file_name().unwrap_or(OsStr::new("Axon.app")));
        copy_bundle(bundle, &staged)?;
        // Again, because copying takes long enough for something else to take the place.
        refuse(target, version, brew)?;
        swap_in(staging, &staged, target, exchange)
    })();
    if placed.is_err() && made {
        // Only an empty folder goes.
        let _ = fs::remove_dir(folder);
    }
    placed
}

pub(super) fn copy_bundle(from: &Path, to: &Path) -> Result<(), Failure> {
    tool(
        Path::new("/usr/bin/ditto"),
        &[from.as_os_str(), to.as_os_str()],
    )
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
        let mut message = format!("Axon could not be placed: {error}.");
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

// MARK: The command on PATH

/// Moves `~/.local/bin/axon` to `cli`. Only a link that leads into the version folders: any other
/// already leads to the fixed place, or belongs to something else.
pub(super) fn repoint_link(home: &Path, cli: &Path) {
    let link = link(home);
    let Some(directory) = link.parent() else {
        return;
    };
    let Ok(destination) = fs::read_link(&link) else {
        return;
    };
    if !is_inside(&directory.join(destination), &versions(home)) {
        return;
    }
    let staged = directory.join(format!(".axon.{}", std::process::id()));
    let _ = fs::remove_file(&staged);
    if let Err(error) = symlink(cli, &staged).and_then(|()| fs::rename(&staged, &link)) {
        let _ = fs::remove_file(&staged);
        eprintln!(
            "axon: could not move {} to {}: {error}",
            link.display(),
            cli.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::update::tests::{make_bundle, names, write_info};

    fn home() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        // `/var` is a link, and callers work with real paths.
        let home = root.path().canonicalize().unwrap();
        (root, home)
    }

    #[test]
    fn a_missing_applications_folder_is_made_for_everyone_to_read() {
        let (_root, home) = home();
        let bundle = home.join("new/Axon.app");
        make_bundle(&bundle, "0.5.1");
        // SAFETY: umask cannot fail. Other tests set the modes they depend on.
        let umask = unsafe { libc::umask(0o077) };
        let placed = place(&bundle, &fixed_app(&home), "0.5.1", None);
        unsafe { libc::umask(umask) };
        placed.unwrap();
        let folder = home.join("Applications");
        assert_eq!(
            fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(names(&folder), ["Axon.app"]);
        assert!(bundle.exists(), "it is a copy");

        // One that is there keeps its mode.
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        place(&bundle, &fixed_app(&home), "0.5.1", None).unwrap();
        assert_eq!(
            fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn a_folder_made_for_a_bundle_that_could_not_be_placed_goes_again() {
        let (_root, home) = home();
        let missing = home.join("missing/Axon.app");
        place(&missing, &fixed_app(&home), "0.5.1", None).unwrap_err();
        assert!(names(&home).is_empty());
    }

    #[test]
    fn what_is_not_an_older_axon_is_refused_and_left_as_it_was() {
        let (_root, home) = home();
        let bundle = home.join("new/Axon.app");
        make_bundle(&bundle, "0.5.1");
        let app = fixed_app(&home);
        let folder = app.parent().unwrap();
        fs::create_dir(folder).unwrap();
        let refused = |why: &str| {
            let failure = place(&bundle, &app, "0.5.1", None).unwrap_err();
            assert!(failure.message.contains(why), "{failure:?}");
            assert_eq!(names(folder), ["Axon.app"]);
        };

        write_info(&app, "com.example", "Axon", "0.1.0");
        refused("is not Axon");
        assert!(app.join("Contents/Info.plist").exists());
        fs::remove_dir_all(&app).unwrap();

        fs::write(&app, "").unwrap();
        refused("is not Axon");
        fs::remove_file(&app).unwrap();

        symlink(&bundle, &app).unwrap();
        refused("is a link");
        fs::remove_file(&app).unwrap();
        symlink(home.join("missing"), &app).unwrap();
        refused("is a link");
        fs::remove_file(&app).unwrap();

        make_bundle(&app, "0.5.2");
        refused("already at 0.5.2, which is newer than 0.5.1");
        assert_eq!(version_of(&app).as_deref(), Some("0.5.2"));
        fs::remove_dir_all(&app).unwrap();

        // An older one, and one with nothing left but its identity.
        make_bundle(&app, "0.5.1-rc.1");
        place(&bundle, &app, "0.5.1", None).unwrap();
        assert_eq!(version_of(&app).as_deref(), Some("0.5.1"));
        fs::remove_dir_all(app.join("Contents/MacOS")).unwrap();
        place(&bundle, &app, "0.5.1", None).unwrap();
        assert!(app.join("Contents/MacOS/Axon").exists());
    }

    #[test]
    fn a_place_this_user_cannot_write_is_refused_whether_or_not_it_is_there() {
        let (_root, home) = home();
        let user = home.join("user");
        let app = fixed_app(&user);
        let read_only = fs::Permissions::from_mode(0o555);
        let writable = fs::Permissions::from_mode(0o755);
        fs::create_dir(&user).unwrap();
        fs::set_permissions(&user, read_only.clone()).unwrap();
        let failure = refuse(&app, "0.5.1", None).unwrap_err();
        assert!(
            failure
                .message
                .starts_with(&format!("{} is not writable", user.display())),
            "{failure:?}"
        );
        fs::set_permissions(&user, writable.clone()).unwrap();
        fs::create_dir(user.join("Applications")).unwrap();
        fs::set_permissions(user.join("Applications"), read_only).unwrap();
        let failure = refuse(&app, "0.5.1", None).unwrap_err();
        assert!(failure.message.contains("Applications is not writable"));
        fs::set_permissions(user.join("Applications"), writable).unwrap();
        fs::remove_dir(user.join("Applications")).unwrap();
        fs::write(user.join("Applications"), "").unwrap();
        refuse(&app, "0.5.1", None).unwrap_err();
    }

    #[test]
    fn only_the_bundle_itself_is_at_the_fixed_place() {
        let (_root, home) = home();
        let elsewhere = home.join("elsewhere/Axon.app");
        make_bundle(&elsewhere, "0.5.1");
        let app = fixed_app(&home);
        assert!(!is_fixed(&app, &home));
        fs::create_dir(app.parent().unwrap()).unwrap();
        symlink(&elsewhere, &app).unwrap();
        assert!(!is_fixed(&elsewhere, &home));
        fs::remove_file(&app).unwrap();
        make_bundle(&app, "0.5.1");
        assert!(is_fixed(&app, &home));
        assert!(!is_fixed(&elsewhere, &home));
    }

    #[test]
    fn only_a_marked_version_folder_of_axons_is_a_versioned_install() {
        let (_root, home) = home();
        for (folder, marked, versioned) in [
            (".local/lib/axon/0.3.4", true, true),
            (".local/lib/axon/1.0.0-rc.1", true, true),
            (".local/lib/axon/0.3.9", false, false),
            (".local/lib/axon/current", true, false),
            (".local/lib/axon/v0.3.4", true, false),
            ("embedder/axon/0.3.4", true, false),
        ] {
            let folder = home.join(folder);
            let app = folder.join("Axon.app");
            fs::create_dir_all(&app).unwrap();
            if marked {
                fs::write(folder.join(MARKER), "").unwrap();
            }
            assert_eq!(is_versioned(&app, &home), versioned, "{}", folder.display());
        }
    }

    #[test]
    fn only_a_link_into_the_version_folders_is_moved() {
        let (_root, home) = home();
        let cli = fixed_app(&home).join(CLI);
        let link = link(&home);
        repoint_link(&home, &cli);
        assert!(!link.is_symlink(), "none is made where none was");
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        for (leads_to, moved) in [
            (versions(&home).join("0.5.0/Axon.app").join(CLI), true),
            (Path::new("../lib/axon/0.5.0/Axon.app").join(CLI), true),
            (home.join("elsewhere/axon"), false),
        ] {
            symlink(&leads_to, &link).unwrap();
            repoint_link(&home, &cli);
            let expected = if moved { &cli } else { &leads_to };
            assert_eq!(&fs::read_link(&link).unwrap(), expected);
            assert_eq!(names(link.parent().unwrap()), ["axon"]);
            fs::remove_file(&link).unwrap();
        }
    }

    #[test]
    fn a_second_holder_of_the_lock_is_refused() {
        let (_root, home) = home();
        let first = lock(&home).unwrap();
        let refused = lock(&home).unwrap_err();
        assert!(refused.message.contains("already running"), "{refused:?}");
        // What a child has between fork and exec.
        let _inherited = first.0.try_clone().unwrap();
        drop(first);
        lock(&home).unwrap();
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
}
