//! Who signed a downloaded Axon.app, and whether this Mac would run it. Nothing else in Axon checks
//! this: the menu runs `axon update` and has no check of its own.
//!
//! None of these calls is privacy-gated.

use super::{BUNDLE_IDENTIFIER, update::tool};
use axon_cli::Failure;
use std::{
    ffi::{CStr, c_char, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr::{null, null_mut},
};

type CFTypeRef = *const c_void;

const UTF8: u32 = 0x0800_0100;
const SIGNING_INFORMATION: u32 = 1 << 1;
const CHECK_ALL_ARCHITECTURES: u32 = 1;
/// The outer seal records only which signature each nested program has. Without this, one whose bytes
/// were changed under its old signature is left for Gatekeeper to notice.
const CHECK_NESTED_CODE: u32 = 1 << 3;
const STRICT_VALIDATE: u32 = 1 << 4;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: CFTypeRef);
    fn CFStringCreateWithBytes(
        allocator: CFTypeRef,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> CFTypeRef;
    fn CFStringGetCString(value: CFTypeRef, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: CFTypeRef,
        path: *const u8,
        length: isize,
        directory: u8,
    ) -> CFTypeRef;
    fn CFDictionaryGetValue(dictionary: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecCodeInfoTeamIdentifier: CFTypeRef;
    fn SecCodeCopySelf(flags: u32, code: *mut CFTypeRef) -> i32;
    fn SecCodeCopySigningInformation(
        code: CFTypeRef,
        flags: u32,
        information: *mut CFTypeRef,
    ) -> i32;
    fn SecRequirementCreateWithString(
        text: CFTypeRef,
        flags: u32,
        requirement: *mut CFTypeRef,
    ) -> i32;
    fn SecStaticCodeCreateWithPath(url: CFTypeRef, flags: u32, code: *mut CFTypeRef) -> i32;
    fn SecStaticCodeCheckValidity(code: CFTypeRef, flags: u32, requirement: CFTypeRef) -> i32;
}

/// A CoreFoundation object this program must release.
struct Owned(CFTypeRef);

impl Owned {
    fn new(value: CFTypeRef) -> Option<Self> {
        (!value.is_null()).then_some(Self(value))
    }

    /// What `create` leaves in its out-pointer, or the status it failed with.
    fn from_call(create: impl FnOnce(*mut CFTypeRef) -> i32) -> Result<Self, i32> {
        let mut value = null();
        match create(&mut value) {
            0 => Self::new(value).ok_or(0),
            status => Err(status),
        }
    }

    fn string(text: &str) -> Option<Self> {
        // SAFETY: the pointer and length describe `text`, which is copied.
        Self::new(unsafe {
            CFStringCreateWithBytes(null(), text.as_ptr(), text.len().try_into().ok()?, UTF8, 0)
        })
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the value is not null and this is its one release.
        unsafe { CFRelease(self.0) }
    }
}

/// Accepts `bundle` only when it is Axon's outer bundle signed by the team that signed this program,
/// and only when Gatekeeper would launch it.
///
/// The team comes from this program rather than from a constant, so an update has to be signed by
/// whoever signed the copy asking. A development build has no team, and is refused rather than allowed
/// to pull in a release it cannot verify.
pub(super) fn verify(bundle: &Path) -> Result<(), Failure> {
    let team = running_team()?;
    check(bundle, &requirement(&team)).map_err(|status| {
        rejected(&format!(
            "it is not signed by {team} as {BUNDLE_IDENTIFIER} (OSStatus {status})"
        ))
    })?;
    gatekeeper(Path::new("/usr/sbin/spctl"), bundle)
}

/// The outer bundle's identifier is fixed because this program and the menu are signed under
/// identifiers of their own.
fn requirement(team: &str) -> String {
    format!(
        "anchor apple generic and identifier \"{BUNDLE_IDENTIFIER}\" \
         and certificate leaf[subject.OU] = \"{team}\""
    )
}

fn running_team() -> Result<String, Failure> {
    // SAFETY: each out-pointer is valid, and `information` outlives the string read from it.
    let information = unsafe {
        Owned::from_call(|code| SecCodeCopySelf(0, code)).and_then(|code| {
            Owned::from_call(|information| {
                SecCodeCopySigningInformation(code.0, SIGNING_INFORMATION, information)
            })
        })
    }
    .map_err(|status| {
        rejected(&format!(
            "the running copy's signing information could not be read (OSStatus {status})"
        ))
    })?;
    let mut buffer = [0; 64];
    // SAFETY: the dictionary's values stay valid while it does, and the buffer's size is its own.
    let found = unsafe {
        let team = CFDictionaryGetValue(information.0, kSecCodeInfoTeamIdentifier);
        !team.is_null() && CFStringGetCString(team, buffer.as_mut_ptr(), 64, UTF8) != 0
    };
    // SAFETY: `buffer` was zeroed, and CFStringGetCString ends what it writes with a NUL.
    let team = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy();
    if !found || team.is_empty() {
        return Err(Failure::failed(
            "This copy of Axon is not signed with a Developer ID, so it cannot verify a release \
             against itself. Install the update with the installer script instead.",
        ));
    }
    Ok(team.into_owned())
}

/// Checks the signature of `bundle` and everything nested in it. The error is the OSStatus.
fn check(bundle: &Path, requirement: &str) -> Result<(), i32> {
    let path = bundle.as_os_str().as_bytes();
    let text = Owned::string(requirement).ok_or(0)?;
    // SAFETY: every object passed is alive for the call, and every out-pointer is valid.
    unsafe {
        let requirement =
            Owned::from_call(|value| SecRequirementCreateWithString(text.0, 0, value))?;
        let length = path.len().try_into().map_err(|_| 0)?;
        let url = Owned::new(CFURLCreateFromFileSystemRepresentation(
            null_mut(),
            path.as_ptr(),
            length,
            1,
        ))
        .ok_or(0)?;
        let code = Owned::from_call(|value| SecStaticCodeCreateWithPath(url.0, 0, value))?;
        let flags = CHECK_ALL_ARCHITECTURES | CHECK_NESTED_CODE | STRICT_VALIDATE;
        match SecStaticCodeCheckValidity(code.0, flags, requirement.0) {
            0 => Ok(()),
            status => Err(status),
        }
    }
}

/// The signature says who made it. Gatekeeper says whether this Mac would run it, which also covers
/// notarization.
fn gatekeeper(spctl: &Path, bundle: &Path) -> Result<(), Failure> {
    let assess = ["-a", "-t", "exec", "-vv"].map(AsRef::as_ref);
    tool(spctl, &[&assess[..], &[bundle.as_os_str()]].concat())
        .map_err(|failure| rejected(&failure.message))
}

fn rejected(detail: &str) -> Failure {
    Failure::failed(format!(
        "The downloaded archive failed signature verification: {detail}. Nothing was installed."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::update::tests::make_bundle;
    use std::{fs, path::PathBuf, process::Command};

    const TEAM: &str = "JBS95V8M7P";
    const IDENTIFIER: &str = "identifier \"com.bleugreen.axon\"";

    fn sign(path: &Path) {
        let signed = Command::new("/usr/bin/codesign")
            .args(["--force", "--sign", "-"])
            .arg(path)
            .output()
            .unwrap();
        assert!(signed.status.success(), "{signed:?}");
    }

    /// An ad-hoc-signed Axon.app of real executables, and its menu's executable.
    fn signed(root: &Path) -> (PathBuf, PathBuf) {
        let app = root.join("Axon.app");
        make_bundle(&app, "0.5.0");
        let menu = app.join("Contents/Library/Applications/Axon Menu.app");
        let [cli, main, menu_main] = [
            app.join("Contents/Resources/bin/axon"),
            app.join("Contents/MacOS/Axon"),
            menu.join("Contents/MacOS/AxonMenu"),
        ];
        for program in [&cli, &main, &menu_main] {
            fs::copy("/usr/bin/true", program).unwrap();
        }
        for path in [&cli, &menu, &app] {
            sign(path);
        }
        (app, menu_main)
    }

    #[test]
    fn the_requirement_names_the_outer_bundle_and_the_team() {
        assert_eq!(
            requirement(TEAM),
            "anchor apple generic and identifier \"com.bleugreen.axon\" and certificate leaf[subject.OU] = \"JBS95V8M7P\""
        );
    }

    #[test]
    fn a_changed_nested_menu_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (app, menu_main) = signed(root.path());
        assert_eq!(check(&app, IDENTIFIER), Ok(()));
        // Under its old signature, which only CHECK_NESTED_CODE looks past.
        let original = fs::read(&menu_main).unwrap();
        let mut changed = original.clone();
        changed[0x4800] ^= 1;
        fs::write(&menu_main, changed).unwrap();
        assert!(check(&app, IDENTIFIER).is_err());
        fs::write(&menu_main, original).unwrap();
        assert_eq!(check(&app, IDENTIFIER), Ok(()));
        // Replaced and signed again, which the outer seal notices.
        fs::copy("/usr/bin/false", &menu_main).unwrap();
        sign(menu_main.ancestors().nth(3).unwrap());
        assert!(check(&app, IDENTIFIER).is_err());
    }

    #[test]
    fn another_signer_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let (ad_hoc, _) = signed(root.path());
        assert!(check(&ad_hoc, &requirement(TEAM)).is_err());
        // Apple's own signature is valid, and is still not this team's.
        let calculator = Path::new("/System/Applications/Calculator.app");
        assert_eq!(check(calculator, "anchor apple"), Ok(()));
        assert!(check(calculator, &requirement(TEAM)).is_err());
        assert!(check(&root.path().join("missing.app"), IDENTIFIER).is_err());
    }

    /// This test is itself such a copy: cargo's builds are signed ad hoc.
    #[test]
    fn a_running_copy_without_a_team_refuses_everything() {
        let root = tempfile::tempdir().unwrap();
        let failure = verify(&signed(root.path()).0).unwrap_err();
        assert!(
            failure.message.contains("not signed with a Developer ID"),
            "{failure:?}"
        );
    }

    #[test]
    fn a_refusal_by_gatekeeper_is_a_refusal() {
        let bundle = Path::new("/tmp/Axon.app");
        assert_eq!(gatekeeper(Path::new("/usr/bin/true"), bundle), Ok(()));
        let failure = gatekeeper(Path::new("/usr/bin/false"), bundle).unwrap_err();
        assert!(
            failure.message.contains("Nothing was installed"),
            "{failure:?}"
        );
    }
}
