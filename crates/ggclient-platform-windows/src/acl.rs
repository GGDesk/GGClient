//! State-directory ACL hardening for Windows, with portable ACL planning.
//!
//! The SID parser, binary SID construction and ACE selection are portable so
//! they are covered by Linux unit tests. The actual `SetNamedSecurityInfoW`
//! call is compiled only on Windows and is reported as not Windows-tested
//! until exercised on a real Windows host.

use std::path::{Path, PathBuf};

/// LocalSystem (`NT AUTHORITY\SYSTEM`).
pub const LOCAL_SYSTEM_SID: &str = "S-1-5-18";
/// Builtin Administrators (`BUILTIN\Administrators`).
pub const BUILTIN_ADMINISTRATORS_SID: &str = "S-1-5-32-544";

/// `FILE_ALL_ACCESS`: full control for SYSTEM and Administrators.
pub const FULL_CONTROL_ACCESS_MASK: u32 = 0x001F_01FF;
/// Modify = `FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE | DELETE`.
pub const MODIFY_ACCESS_MASK: u32 = 0x0013_01BF;
/// `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`: children inherit the ACE.
pub const DIRECTORY_INHERITANCE_FLAGS: u32 = 0x0000_0003;

const SID_REVISION: u8 = 1;
const MAX_SUB_AUTHORITIES: usize = 15;
const MAX_IDENTIFIER_AUTHORITY: u64 = 0x0000_FFFF_FFFF_FFFF;
const MAX_SID_STRING_LEN: usize = 256;

/// One explicit allow ACE in the directory DACL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectoryAce {
    /// Binary Windows SID (revision, sub-authority count, 48-bit authority, RIDs).
    pub sid: Vec<u8>,
    /// Windows access mask.
    pub access_mask: u32,
    /// ACE inheritance flags (directory object and container inheritance here).
    pub inheritance_flags: u32,
}

/// Typed errors from ACL planning and hardening. Windows failures carry the
/// failing operation and Windows error/HRESULT code, never a silent success.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AclError {
    #[error("invalid SID string {sid:?}: {reason}")]
    InvalidSid { sid: String, reason: String },
    #[error("invalid state-directory path {path:?}: {reason}")]
    InvalidPath { path: PathBuf, reason: &'static str },
    #[error("OpenProcessToken failed with Windows error 0x{code:08X}")]
    OpenProcessToken { code: u32 },
    #[error("GetTokenInformation(TokenUser) failed with Windows error 0x{code:08X}")]
    TokenUser { code: u32 },
    #[error("current process token has no user SID")]
    MissingTokenUser,
    #[error("ConvertSidToStringSidW failed with Windows error 0x{code:08X}")]
    ConvertSidToString { code: u32 },
    #[error("current process token user SID is not valid UTF-16")]
    TokenUserEncoding,
    #[error("SetEntriesInAclW failed with Windows error 0x{code:08X}")]
    BuildAcl { code: u32 },
    #[error("SetNamedSecurityInfoW failed for {path}: Windows error 0x{code:08X}")]
    ApplyDirectoryAcl { path: PathBuf, code: u32 },
}

fn is_unsigned_decimal(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

/// Parses an `S-1-...` SID string into its Windows binary representation.
///
/// Rejects malformed SIDs, revisions other than 1, identifier authorities over
/// 48 bits, more than 15 sub-authorities and out-of-range sub-authority values.
pub fn sid_to_bytes(sid: &str) -> Result<Vec<u8>, AclError> {
    let invalid = |reason: &str| AclError::InvalidSid {
        sid: sid.to_string(),
        reason: reason.to_string(),
    };
    if sid.len() > MAX_SID_STRING_LEN {
        return Err(invalid("SID string is too long"));
    }

    let mut parts = sid.split('-');
    match parts.next() {
        Some(prefix) if prefix.eq_ignore_ascii_case("S") => {}
        _ => return Err(invalid("must start with S-")),
    }

    let revision_text = parts.next().ok_or_else(|| invalid("missing revision"))?;
    if !is_unsigned_decimal(revision_text) {
        return Err(invalid("revision must be an unsigned decimal integer"));
    }
    let revision: u8 = revision_text
        .parse()
        .map_err(|_| invalid("revision is out of range"))?;
    if revision != SID_REVISION {
        return Err(invalid("unsupported SID revision (expected 1)"));
    }

    let authority_text = parts
        .next()
        .ok_or_else(|| invalid("missing identifier authority"))?;
    if !is_unsigned_decimal(authority_text) {
        return Err(invalid(
            "identifier authority must be an unsigned decimal integer",
        ));
    }
    let authority: u64 = authority_text
        .parse()
        .map_err(|_| invalid("identifier authority is out of range"))?;
    if authority > MAX_IDENTIFIER_AUTHORITY {
        return Err(invalid("identifier authority exceeds 48 bits"));
    }

    let mut sub_authorities = Vec::new();
    for part in parts {
        if sub_authorities.len() >= MAX_SUB_AUTHORITIES {
            return Err(invalid("SID has more than 15 sub-authorities"));
        }
        if !is_unsigned_decimal(part) {
            return Err(invalid("sub-authority must be an unsigned decimal integer"));
        }
        let value: u32 = part
            .parse()
            .map_err(|_| invalid("sub-authority is out of range"))?;
        sub_authorities.push(value);
    }
    if sub_authorities.is_empty() {
        return Err(invalid("at least one sub-authority is required"));
    }

    let mut bytes = Vec::with_capacity(8 + sub_authorities.len() * 4);
    bytes.push(revision);
    bytes.push(sub_authorities.len() as u8);
    // The 48-bit identifier authority is stored big-endian (six bytes).
    bytes.extend_from_slice(&authority.to_be_bytes()[2..]);
    for sub_authority in sub_authorities {
        // Sub-authorities are stored little-endian.
        bytes.extend_from_slice(&sub_authority.to_le_bytes());
    }
    Ok(bytes)
}

/// Selects the explicit allow ACEs for the state-directory DACL.
///
/// `SYSTEM` and Administrators always receive full control. The current
/// process token user (the provisioning account, console user or service
/// account) receives Modify rights. If that token user is already one of the
/// two well-known SIDs, the redundant lower-rights ACE is omitted because the
/// existing full-control ACE already covers it. Every ACE is inheritable so
/// state files created after hardening, including `device-token.dpapi`,
/// inherit the restricted DACL.
pub fn directory_acl_entries(
    current_process_user_sid: &str,
) -> Result<Vec<DirectoryAce>, AclError> {
    let system_sid = sid_to_bytes(LOCAL_SYSTEM_SID)?;
    let administrators_sid = sid_to_bytes(BUILTIN_ADMINISTRATORS_SID)?;
    let user_sid = sid_to_bytes(current_process_user_sid)?;

    let mut entries = Vec::with_capacity(3);
    entries.push(DirectoryAce {
        sid: system_sid.clone(),
        access_mask: FULL_CONTROL_ACCESS_MASK,
        inheritance_flags: DIRECTORY_INHERITANCE_FLAGS,
    });
    entries.push(DirectoryAce {
        sid: administrators_sid.clone(),
        access_mask: FULL_CONTROL_ACCESS_MASK,
        inheritance_flags: DIRECTORY_INHERITANCE_FLAGS,
    });
    if user_sid != system_sid && user_sid != administrators_sid {
        entries.push(DirectoryAce {
            sid: user_sid,
            access_mask: MODIFY_ACCESS_MASK,
            inheritance_flags: DIRECTORY_INHERITANCE_FLAGS,
        });
    }
    Ok(entries)
}

/// Replaces the directory DACL on Windows with a protected DACL containing
/// explicit allow ACEs only for LocalSystem, Builtin Administrators and the
/// current process token user SID. Protected-DACL semantics remove inherited
/// ACEs from the directory.
///
/// On non-Windows this is an explicit logged no-op with the same signature.
#[cfg(windows)]
pub fn harden_directory_acl(path: &Path) -> Result<(), AclError> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;

    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, SetEntriesInAclW, SetNamedSecurityInfoW, EXPLICIT_ACCESS_W,
        GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN,
        TRUSTEE_W,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenUser, ACE_FLAGS, ACL, DACL_SECURITY_INFORMATION,
        OBJECT_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSID, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    struct OwnedToken(HANDLE);
    impl Drop for OwnedToken {
        fn drop(&mut self) {
            // SAFETY: closes the process token handle returned by OpenProcessToken.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    struct OwnedAcl(*mut ACL);
    impl Drop for OwnedAcl {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: frees the ACL allocated by SetEntriesInAclW.
                unsafe {
                    let _ = LocalFree(HLOCAL(self.0 as _));
                }
            }
        }
    }

    fn encode_path(path: &Path) -> Result<Vec<u16>, AclError> {
        if path.as_os_str().is_empty() {
            return Err(AclError::InvalidPath {
                path: path.to_path_buf(),
                reason: "path is empty",
            });
        }
        let mut wide = Vec::new();
        for unit in path.as_os_str().encode_wide() {
            if unit == 0 {
                return Err(AclError::InvalidPath {
                    path: path.to_path_buf(),
                    reason: "path contains an interior NUL",
                });
            }
            wide.push(unit);
        }
        wide.push(0);
        Ok(wide)
    }

    fn current_process_user_sid_string() -> Result<String, AclError> {
        let mut token = HANDLE::default();
        // SAFETY: token is a valid out-pointer; GetCurrentProcess returns a pseudo-handle.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.map_err(
            |err| AclError::OpenProcessToken {
                code: err.code().0 as u32,
            },
        )?;
        let token = OwnedToken(token);

        let mut needed: u32 = 0;
        // SAFETY: null buffer with zero length queries the required TokenUser size.
        let size_query = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut needed) };
        if needed == 0 {
            return Err(AclError::TokenUser {
                code: size_query.err().map(|err| err.code().0 as u32).unwrap_or(0),
            });
        }

        // u64 backing storage is aligned for TOKEN_USER's pointer field.
        let word_count = (needed as usize).div_ceil(size_of::<u64>());
        let mut buffer = vec![0u64; word_count];
        // SAFETY: buffer is at least `needed` bytes and properly aligned;
        // Windows writes TOKEN_USER plus its embedded SID into the buffer.
        unsafe {
            GetTokenInformation(
                token.0,
                TokenUser,
                Some(buffer.as_mut_ptr().cast::<c_void>()),
                needed,
                &mut needed,
            )
        }
        .map_err(|err| AclError::TokenUser {
            code: err.code().0 as u32,
        })?;
        if needed as usize > word_count * size_of::<u64>() {
            return Err(AclError::TokenUser { code: 0 });
        }

        // SAFETY: GetTokenInformation(TokenUser) succeeded and initialized a
        // TOKEN_USER at the start of the aligned buffer.
        let token_user = unsafe { &*buffer.as_ptr().cast::<TOKEN_USER>() };
        let user_sid = token_user.User.Sid;
        if user_sid.is_invalid() {
            return Err(AclError::MissingTokenUser);
        }

        let mut sid_text = PWSTR::null();
        // SAFETY: user_sid is valid for the life of `buffer`; Windows allocates
        // the returned string which is freed with LocalFree below.
        unsafe { ConvertSidToStringSidW(user_sid, &mut sid_text) }.map_err(|err| {
            AclError::ConvertSidToString {
                code: err.code().0 as u32,
            }
        })?;
        // SAFETY: sid_text is a NUL-terminated UTF-16 string allocated by Windows.
        let decoded = unsafe { sid_text.to_string() };
        if !sid_text.is_null() {
            // SAFETY: frees the string allocated by ConvertSidToStringSidW.
            unsafe {
                let _ = LocalFree(HLOCAL(sid_text.0 as _));
            }
        }
        decoded.map_err(|_| AclError::TokenUserEncoding)
    }

    fn apply_directory_acl(
        path: &Path,
        wide_path: &[u16],
        entries: &[DirectoryAce],
    ) -> Result<(), AclError> {
        let explicit_access: Vec<EXPLICIT_ACCESS_W> = entries
            .iter()
            .map(|entry| EXPLICIT_ACCESS_W {
                grfAccessPermissions: entry.access_mask,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: ACE_FLAGS(entry.inheritance_flags),
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_UNKNOWN,
                    ptstrName: PWSTR(entry.sid.as_ptr() as *mut u16),
                },
            })
            .collect();

        let mut new_acl: *mut ACL = std::ptr::null_mut();
        // SAFETY: each Trustee.ptstrName points at a live binary SID in
        // `entries`; oldacl is null so the new ACL contains only these ACEs.
        let status = unsafe { SetEntriesInAclW(Some(&explicit_access), None, &mut new_acl) };
        let new_acl = OwnedAcl(new_acl);
        if status.0 != 0 || new_acl.0.is_null() {
            return Err(AclError::BuildAcl { code: status.0 });
        }

        let security_info = OBJECT_SECURITY_INFORMATION(
            DACL_SECURITY_INFORMATION.0 | PROTECTED_DACL_SECURITY_INFORMATION.0,
        );
        // SAFETY: wide_path is NUL-terminated, new_acl is a valid ACL from
        // SetEntriesInAclW, and owner/group/SACL are intentionally untouched.
        // PROTECTED_DACL_SECURITY_INFORMATION removes inherited directory ACEs.
        let status = unsafe {
            SetNamedSecurityInfoW(
                PCWSTR(wide_path.as_ptr()),
                SE_FILE_OBJECT,
                security_info,
                None::<&PSID>,
                None::<&PSID>,
                Some(new_acl.0 as *const ACL),
                None,
            )
        };
        if status.0 != 0 {
            return Err(AclError::ApplyDirectoryAcl {
                path: path.to_path_buf(),
                code: status.0,
            });
        }
        Ok(())
    }

    let wide_path = encode_path(path)?;
    let token_user_sid = current_process_user_sid_string()?;
    let entries = directory_acl_entries(&token_user_sid)?;
    apply_directory_acl(path, &wide_path, &entries)?;
    tracing::info!(
        path = %path.display(),
        "hardened state-directory ACL with protected SYSTEM/Administrators/current-user DACL"
    );
    Ok(())
}

/// Non-Windows builds use the same signature as a no-op and record that ACL
/// hardening is Windows-only.
#[cfg(not(windows))]
pub fn harden_directory_acl(path: &Path) -> Result<(), AclError> {
    tracing::info!(
        path = %path.display(),
        platform = std::env::consts::OS,
        "state-directory ACL hardening is Windows-only; skipped (no-op)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sid_bytes_for_system_and_administrators_match_windows_layout() {
        assert_eq!(
            sid_to_bytes(LOCAL_SYSTEM_SID).unwrap(),
            vec![1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]
        );
        assert_eq!(
            sid_to_bytes(BUILTIN_ADMINISTRATORS_SID).unwrap(),
            vec![1, 2, 0, 0, 0, 0, 0, 5, 32, 0, 0, 0, 32, 2, 0, 0]
        );
    }

    #[test]
    fn sid_bytes_encode_domain_sid_and_48_bit_authority() {
        let domain_sid = "S-1-5-21-3623811015-3361044348-30300820-1013";
        let mut expected = vec![1, 5, 0, 0, 0, 0, 0, 5];
        for value in [21u32, 3623811015, 3361044348, 30300820, 1013] {
            expected.extend_from_slice(&value.to_le_bytes());
        }
        assert_eq!(sid_to_bytes(domain_sid).unwrap(), expected);

        let max_authority = "S-1-281474976710655-1";
        assert_eq!(
            sid_to_bytes(max_authority).unwrap(),
            vec![1, 1, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 1, 0, 0, 0]
        );
        assert!(sid_to_bytes("s-1-5-18").is_ok());
    }

    #[test]
    fn sid_parser_rejects_malformed_or_out_of_range_sids() {
        let too_many_sub_authorities = format!("S-1-5{}", "-1".repeat(16));
        let invalid = [
            String::new(),
            "S".to_string(),
            "S-1".to_string(),
            "S-2-5-18".to_string(),
            "S-1-5".to_string(),
            "S-1-5-".to_string(),
            "S-1-5--1".to_string(),
            "S-1-5-+18".to_string(),
            "S-1-5-18 ".to_string(),
            "X-1-5-18".to_string(),
            "S-1-5-4294967296".to_string(),
            "S-1-281474976710656-1".to_string(),
            too_many_sub_authorities,
        ];
        for sid in invalid {
            assert!(
                matches!(sid_to_bytes(&sid), Err(AclError::InvalidSid { .. })),
                "expected invalid SID for {sid:?}"
            );
        }
    }

    #[test]
    fn acl_selection_grants_only_system_admins_and_current_user() {
        assert_eq!(FULL_CONTROL_ACCESS_MASK, 0x001F_01FF);
        assert_eq!(MODIFY_ACCESS_MASK, 0x0013_01BF);
        assert_eq!(DIRECTORY_INHERITANCE_FLAGS, 0x0000_0003);

        let user_sid = "S-1-5-21-3623811015-3361044348-30300820-1001";
        let entries = directory_acl_entries(user_sid).unwrap();
        assert_eq!(entries.len(), 3);

        assert_eq!(
            entries[0],
            DirectoryAce {
                sid: sid_to_bytes(LOCAL_SYSTEM_SID).unwrap(),
                access_mask: FULL_CONTROL_ACCESS_MASK,
                inheritance_flags: DIRECTORY_INHERITANCE_FLAGS,
            }
        );
        assert_eq!(
            entries[1],
            DirectoryAce {
                sid: sid_to_bytes(BUILTIN_ADMINISTRATORS_SID).unwrap(),
                access_mask: FULL_CONTROL_ACCESS_MASK,
                inheritance_flags: DIRECTORY_INHERITANCE_FLAGS,
            }
        );
        assert_eq!(
            entries[2],
            DirectoryAce {
                sid: sid_to_bytes(user_sid).unwrap(),
                access_mask: MODIFY_ACCESS_MASK,
                inheritance_flags: DIRECTORY_INHERITANCE_FLAGS,
            }
        );
        assert!(entries
            .iter()
            .all(|entry| entry.inheritance_flags == DIRECTORY_INHERITANCE_FLAGS));
    }

    #[test]
    fn acl_selection_dedupes_system_or_administrators_token_user() {
        for token_user_sid in [LOCAL_SYSTEM_SID, BUILTIN_ADMINISTRATORS_SID] {
            let entries = directory_acl_entries(token_user_sid).unwrap();
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].sid, sid_to_bytes(LOCAL_SYSTEM_SID).unwrap());
            assert_eq!(entries[0].access_mask, FULL_CONTROL_ACCESS_MASK);
            assert_eq!(
                entries[1].sid,
                sid_to_bytes(BUILTIN_ADMINISTRATORS_SID).unwrap()
            );
            assert_eq!(entries[1].access_mask, FULL_CONTROL_ACCESS_MASK);
            assert_eq!(entries[1].inheritance_flags, DIRECTORY_INHERITANCE_FLAGS);
        }
    }

    #[test]
    fn acl_selection_propagates_invalid_token_user_sid_error() {
        assert!(matches!(
            directory_acl_entries("not-a-sid"),
            Err(AclError::InvalidSid { .. })
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn non_windows_acl_hardening_is_a_same_signature_noop() {
        assert_eq!(harden_directory_acl(Path::new("unused-noop-path")), Ok(()));
    }
}
