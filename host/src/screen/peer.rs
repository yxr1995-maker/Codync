//! Who may be on the other end of `screen.sock`. The helper there sees the screen, types (the
//! logins `type_login` types included) and on macOS acts with Codync Screen's Screen Recording and
//! Accessibility grants, so the host talks only to the helper Codync ships: on macOS a peer whose
//! code signature is Codync's team's Codync Screen (read from the kernel's audit token, so a
//! reused pid can't pass), on Linux the `codync-screen` this host started. The helpers check the
//! host the same way (`apps/screen-macos/PeerIdentity.swift`, `apps/screen-linux/src/peer.rs`).

use serde::{Deserialize, Serialize};

/// Why a peer was refused, as `screen_peer_refused` reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The kernel couldn't say who the peer is (it may have quit already).
    Unidentified,
    /// macOS: not signed by Codync's team as the expected program.
    WrongSignature,
    /// Linux: another user's process, or not the helper this host started.
    NotOurs,
}

impl Refusal {
    /// The `reason` a helper sends in its `refused` notification, back as a refusal.
    pub(super) fn parse(reason: &str) -> Option<Self> {
        serde_json::from_value(serde_json::Value::String(reason.to_owned())).ok()
    }
}

/// The Apple team that signs every Codync build, development builds included (`DEVELOPMENT_TEAM`
/// in `apps/project.yml`, checked by a test below).
#[cfg(any(target_os = "macos", test))]
const TEAM_ID: &str = "7FUM8A8H72";

/// The code requirement Codync Screen meets: Apple's chain, Codync's team, this environment's
/// bundle identifier (`CODYNC_SCREEN_BUNDLE_ID` in `apps/project.yml`).
#[cfg(any(target_os = "macos", test))]
fn screen_identifier(environment: crate::environment::Environment) -> &'static str {
    match environment {
        crate::environment::Environment::Main => "com.pokai.Codync.screen",
        crate::environment::Environment::Dev => "com.pokai.Codync.dev.screen",
    }
}

/// The upstream Apple chain + Team ID requirement. Unchanged whenever no fork cert fingerprint is injected.
#[cfg(any(target_os = "macos", test))]
fn screen_requirement(environment: crate::environment::Environment) -> String {
    let identifier = screen_identifier(environment);
    format!(r#"anchor apple generic and certificate leaf[subject.OU] = "{TEAM_ID}" and identifier "{identifier}""#)
}

#[cfg(any(target_os = "macos", test))]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// A build-time-injected leaf certificate SHA-256: exactly 64 hex digits (either case), 32 bytes.
/// A machine's certificate fingerprint is never hardcoded in source.
#[cfg(any(target_os = "macos", test))]
fn parse_cert_sha256(raw: Option<&str>) -> Option<[u8; 32]> {
    let text = raw?;
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, pair) in text.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        out[i] = hex_nibble(pair[0])? * 16 + hex_nibble(pair[1])?;
    }
    Some(out)
}

/// Whether the connected `stream` is Codync Screen.
#[cfg(target_os = "macos")]
pub(super) fn check_helper(stream: &tokio::net::UnixStream, _spawned: Option<u32>) -> Result<(), Refusal> {
    use std::os::fd::AsRawFd;
    if option_env!("CODYNC_FORK_SIGNING_CERT_SHA256").is_some() {
        // A build pinned to the local fork signing certificate never falls back to another signer.
        let expected =
            parse_cert_sha256(option_env!("CODYNC_FORK_SIGNING_CERT_SHA256")).ok_or(Refusal::WrongSignature)?;
        let code = guest_code(stream.as_raw_fd())?;
        return verify_pinned_code(&code, screen_identifier(crate::environment::Environment::current()), &expected);
    }
    signed_as(stream.as_raw_fd(), &screen_requirement(crate::environment::Environment::current()))
}

/// Whether the connected `stream` is the `codync-screen` this host started (`spawned`), run by this user.
#[cfg(target_os = "linux")]
pub(super) fn check_helper(stream: &tokio::net::UnixStream, spawned: Option<u32>) -> Result<(), Refusal> {
    let cred = stream.peer_cred().map_err(|_| Refusal::Unidentified)?;
    let pid = cred.pid().and_then(|p| u32::try_from(p).ok()).ok_or(Refusal::Unidentified)?;
    // SAFETY: geteuid has no preconditions and can't fail.
    let me = unsafe { libc::geteuid() };
    if cred.uid() == me && spawned == Some(pid) { Ok(()) } else { Err(Refusal::NotOurs) }
}

/// Whether the process on the other end of `fd` meets the code `requirement`, identified by its
/// audit token (pid and pid version), not by a pid another process could take over.
#[cfg(target_os = "macos")]
fn guest_code(fd: std::os::fd::RawFd) -> Result<security_framework::os::macos::code_signing::SecCode, Refusal> {
    use core_foundation::base::TCFType;
    use core_foundation::data::CFData;
    use security_framework::os::macos::code_signing::{Flags, GuestAttributes, SecCode};

    let mut token = [0u8; 32];
    let mut len = libc::socklen_t::try_from(token.len()).expect("32 fits in socklen_t");
    // SAFETY: `token` is a writable buffer of `len` bytes, as LOCAL_PEERTOKEN's audit_token_t needs.
    let read = unsafe {
        libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERTOKEN, token.as_mut_ptr().cast(), &raw mut len)
    };
    if read != 0 || len as usize != token.len() {
        return Err(Refusal::Unidentified);
    }
    let token = CFData::from_buffer(&token);
    let mut attributes = GuestAttributes::new();
    attributes.set_audit_token(token.as_concrete_TypeRef());
    SecCode::copy_guest_with_attribues(None, &attributes, Flags::NONE).map_err(|_| Refusal::Unidentified)
}

#[cfg(target_os = "macos")]
fn signed_as(fd: std::os::fd::RawFd, requirement: &str) -> Result<(), Refusal> {
    use security_framework::os::macos::code_signing::{Flags, SecRequirement};
    let code = guest_code(fd)?;
    let requirement: SecRequirement = requirement.parse().map_err(|_| Refusal::WrongSignature)?;
    code.check_validity(Flags::NONE, &requirement).map_err(|_| Refusal::WrongSignature)
}

/// Strict verification against a build-time leaf certificate SHA-256 without any Apple-anchor fallback:
/// the code signature itself must be valid (`SecCodeCheckValidity` with no requirement, so self-signed chains
/// need no system root trust), the signing identifier must match, and leaf[0]'s DER SHA-256 must match.
#[cfg(target_os = "macos")]
fn verify_pinned_code(
    code: &security_framework::os::macos::code_signing::SecCode,
    identifier: &str,
    expected: &[u8; 32],
) -> Result<(), Refusal> {
    use core_foundation::base::TCFType;
    use sha2::{Digest, Sha256};
    use std::ffi::c_void;

    type CfRef = *const c_void;
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecCodeInfoIdentifier: CfRef;
        static kSecCodeInfoCertificates: CfRef;
        fn SecCodeCheckValidity(code: CfRef, flags: u32, requirement: CfRef) -> i32;
        fn SecCodeCopySigningInformation(code: CfRef, flags: u32, info: *mut CfRef) -> i32;
        fn SecCertificateCopyData(cert: CfRef) -> CfRef;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: CfRef);
        fn CFDictionaryGetValue(dict: CfRef, key: CfRef) -> CfRef;
        fn CFArrayGetCount(array: CfRef) -> isize;
        fn CFArrayGetValueAtIndex(array: CfRef, index: isize) -> CfRef;
        fn CFDataGetLength(data: CfRef) -> isize;
        fn CFDataGetBytePtr(data: CfRef) -> *const u8;
        fn CFStringGetLength(s: CfRef) -> isize;
        fn CFStringGetMaximumSizeForEncoding(len: isize, encoding: u32) -> isize;
        fn CFStringGetCString(s: CfRef, buffer: *mut core::ffi::c_char, size: isize, encoding: u32) -> u8;
    }
    const K_SEC_CS_SIGNING_INFORMATION: u32 = 0x02;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    // SAFETY: `code` is a live SecCodeRef from `guest_code`; pointers from Security/CF are checked before use
    // and every +1 CF object is released after copying into owned Rust memory.
    unsafe {
        let cref = code.as_concrete_TypeRef().cast::<c_void>();
        if SecCodeCheckValidity(cref, 0, std::ptr::null()) != 0 {
            return Err(Refusal::WrongSignature);
        }
        let mut info: CfRef = std::ptr::null();
        if SecCodeCopySigningInformation(cref, K_SEC_CS_SIGNING_INFORMATION, &raw mut info) != 0 || info.is_null() {
            return Err(Refusal::WrongSignature);
        }
        let id_val = CFDictionaryGetValue(info, kSecCodeInfoIdentifier);
        let mut matched_id = false;
        if !id_val.is_null() {
            let len = CFStringGetLength(id_val);
            let cap = CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) + 1;
            let mut buf = vec![0u8; usize::try_from(cap.max(0)).unwrap_or(0)];
            if CFStringGetCString(id_val, buf.as_mut_ptr().cast(), cap, K_CF_STRING_ENCODING_UTF8) != 0 {
                let got = std::ffi::CStr::from_ptr(buf.as_ptr().cast()).to_bytes();
                matched_id = got == identifier.as_bytes();
            }
        }
        if !matched_id {
            CFRelease(info);
            return Err(Refusal::WrongSignature);
        }
        let certs = CFDictionaryGetValue(info, kSecCodeInfoCertificates);
        let leaf = if !certs.is_null() && CFArrayGetCount(certs) > 0 {
            CFArrayGetValueAtIndex(certs, 0)
        } else {
            std::ptr::null()
        };
        if leaf.is_null() {
            CFRelease(info);
            return Err(Refusal::WrongSignature); // ad-hoc or unsigned: no signing certificate at all
        }
        let data = SecCertificateCopyData(leaf);
        CFRelease(info);
        if data.is_null() {
            return Err(Refusal::WrongSignature);
        }
        let n = CFDataGetLength(data);
        let ptr = CFDataGetBytePtr(data);
        let der = if n > 0 && !ptr.is_null() {
            std::slice::from_raw_parts(ptr, usize::try_from(n).unwrap_or(0))
        } else {
            &[]
        };
        let digest = Sha256::digest(der);
        CFRelease(data);
        if digest[..] == expected[..] { Ok(()) } else { Err(Refusal::WrongSignature) }
    }
}

/// e2e sandboxes put a stand-in helper on the socket (`apps/desktop/e2e/screen-helper-stand-in.mjs`):
/// development builds started with `CODYNC_SCREEN_HELPER_UNVERIFIED=1` take any helper. Production never does.
pub(super) fn unverified_allowed() -> bool {
    crate::environment::Environment::current() == crate::environment::Environment::Dev
        && std::env::var_os("CODYNC_SCREEN_HELPER_UNVERIFIED").is_some_and(|v| v == "1")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_id_matches_the_xcode_project() {
        let project = include_str!("../../../apps/project.yml");
        assert!(
            project.contains(&format!("DEVELOPMENT_TEAM: {TEAM_ID}")),
            "TEAM_ID must be apps/project.yml's DEVELOPMENT_TEAM"
        );
        for env in [crate::environment::Environment::Main, crate::environment::Environment::Dev] {
            let requirement = screen_requirement(env);
            let id = requirement.rsplit('"').nth(1).unwrap();
            assert!(
                project.contains(&format!("CODYNC_SCREEN_BUNDLE_ID: {id}")),
                "{id} must be a CODYNC_SCREEN_BUNDLE_ID"
            );
        }
    }

    /// The release job checks the signed Mac app against the requirements each side enforces.
    #[test]
    fn the_release_job_checks_both_requirements() {
        let release = include_str!("../../../.github/workflows/release-desktop.yml");
        let main = screen_requirement(crate::environment::Environment::Main);
        let screen = main.rsplit('"').nth(1).unwrap();
        for needed in [
            format!(r#"subject.OU] = "{TEAM_ID}""#),
            format!(r#"identifier \"{screen}\""#),
            r#"identifier \"codync-host\""#.to_owned(),
        ] {
            assert!(release.contains(&needed), "release-desktop.yml must verify {needed}");
        }
    }

    #[test]
    fn cert_fingerprint_parses_only_64_hex_and_ignores_case() {
        let lower = "0123456789abcdef".repeat(4);
        let parsed = parse_cert_sha256(Some(&lower)).expect("64 hex digits");
        assert_eq!(parsed[0], 0x01);
        assert_eq!(parsed[31], 0xef);
        let upper = lower.to_uppercase();
        assert_eq!(parse_cert_sha256(Some(&upper)), Some(parsed));
        for bad in [None, Some(""), Some("00"), Some("zz")] {
            assert_eq!(parse_cert_sha256(bad), None);
        }
        assert_eq!(parse_cert_sha256(Some(&lower[..63])), None);
        assert_eq!(parse_cert_sha256(Some(&(lower.clone() + "0"))), None);
        assert_eq!(parse_cert_sha256(Some(&format!(" {lower}"))), None);
        assert_eq!(parse_cert_sha256(Some(&format!("{}g", &lower[..63]))), None);
        // The upstream requirement never embeds a local certificate fingerprint.
        let req = screen_requirement(crate::environment::Environment::Main);
        assert!(req.contains("anchor apple generic") && req.contains(TEAM_ID));
    }

    #[test]
    fn refusals_read_back_from_a_helper() {
        for r in [Refusal::Unidentified, Refusal::WrongSignature, Refusal::NotOurs] {
            let name = serde_json::to_value(r).unwrap();
            assert_eq!(Refusal::parse(name.as_str().unwrap()), Some(r));
        }
        assert_eq!(Refusal::parse("bogus"), None);
    }

    /// An unrelated process of the same user (here the test itself, on a socket pair) is refused.
    #[tokio::test]
    #[cfg(unix)]
    async fn an_unrelated_same_user_process_is_refused() {
        let (ours, _theirs) = tokio::net::UnixStream::pair().unwrap();
        assert!(check_helper(&ours, Some(1)).is_err());
        assert!(check_helper(&ours, None).is_err());
    }

    /// Linux: the helper this host started passes; the same user's other processes don't.
    #[tokio::test]
    #[cfg(target_os = "linux")]
    async fn linux_takes_only_the_helper_it_started() {
        let (ours, _theirs) = tokio::net::UnixStream::pair().unwrap();
        assert_eq!(check_helper(&ours, Some(std::process::id())), Ok(()));
        assert_eq!(check_helper(&ours, Some(std::process::id() + 1)), Err(Refusal::NotOurs));
    }

    /// macOS: the check reads the real peer's signature. `nc`, an Apple platform binary in another
    /// process, meets `anchor apple` and fails Codync Screen's requirement.
    #[tokio::test]
    #[cfg(target_os = "macos")]
    async fn macos_checks_the_peers_code_signature() {
        use std::os::fd::AsRawFd;
        // `/tmp`: the per-user temporary folder's path is too long for a socket.
        let path = std::path::PathBuf::from(format!("/tmp/codync-peer-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let mut nc = std::process::Command::new("/usr/bin/nc")
            .arg("-U")
            .arg(&path)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let (stream, _) = listener.accept().await.unwrap();
        assert_eq!(signed_as(stream.as_raw_fd(), "anchor apple"), Ok(()));
        assert_eq!(check_helper(&stream, None), Err(Refusal::WrongSignature));
        let _ = nc.kill();
        let _ = nc.wait();
        let _ = std::fs::remove_file(&path);
    }
}
