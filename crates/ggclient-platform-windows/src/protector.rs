//! Windows DPAPI credential protection (`CryptProtectData`/`CryptUnprotectData`)
//! with fixed application entropy. Token blobs are protected with
//! `CRYPTPROTECT_LOCAL_MACHINE` so the installed service (running as
//! LocalSystem) can decrypt a token provisioned by an elevated administrator
//! without help from that administrator's logon profile; the state-directory
//! DACL is what limits who can read the ciphertext file. The implementation is
//! cfg(windows); on Linux it compiles but returns an explicit unsupported
//! error so the portable crates can be built/tested with the gated dev
//! fallback instead.

#[cfg(not(windows))]
use ggclient_agent_storage::{SecretProtector, StorageError};

#[derive(Debug, Default, Clone, Copy)]
pub struct DpapiProtector;

impl DpapiProtector {
    pub fn new() -> Self {
        Self
    }
}

#[cfg(windows)]
mod imp {
    use ggclient_agent_storage::{SecretProtector, StorageError, APP_ENTROPY};
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_LOCAL_MACHINE,
        CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    use super::DpapiProtector;

    /// Machine-scoped protection: `provision` runs as an elevated admin while
    /// the service runs as LocalSystem, so user-scoped DPAPI blobs are
    /// undecryptable by the service. The fixed entropy plus the restricted
    /// state-directory ACL (SYSTEM/Administrators/current user) keep
    /// protection at rest; no interactive UI is allowed.
    pub(super) const PROTECT_FLAGS: u32 = CRYPTPROTECT_UI_FORBIDDEN | CRYPTPROTECT_LOCAL_MACHINE;

    fn entropy_blob() -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: APP_ENTROPY.len() as u32,
            pbData: APP_ENTROPY.as_ptr() as *mut u8,
        }
    }

    fn blob_from(bytes: &mut [u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: bytes.len() as u32,
            pbData: bytes.as_mut_ptr(),
        }
    }

    impl SecretProtector for DpapiProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, StorageError> {
            if plaintext.is_empty() {
                return Err(StorageError::Secret(
                    "refusing to protect empty secret".into(),
                ));
            }
            let mut input_bytes = plaintext.to_vec();
            let input = blob_from(&mut input_bytes);
            let entropy = entropy_blob();
            let mut output = CRYPT_INTEGER_BLOB::default();
            // SAFETY: pointers reference valid buffers for the duration of the call;
            // DPAPI allocates `output.pbData`, which is freed with LocalFree below.
            unsafe {
                CryptProtectData(
                    &input,
                    None,
                    Some(&entropy),
                    None,
                    None,
                    PROTECT_FLAGS,
                    &mut output,
                )
            }
            .map_err(|e| StorageError::Secret(format!("DPAPI CryptProtectData failed: {e}")))?;
            let result = if output.pbData.is_null() || output.cbData == 0 {
                Err(StorageError::Secret(
                    "DPAPI returned empty ciphertext".into(),
                ))
            } else {
                // SAFETY: DPAPI guarantees pbData points to cbData bytes until LocalFree.
                Ok(
                    unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }
                        .to_vec(),
                )
            };
            if !output.pbData.is_null() {
                // SAFETY: frees memory allocated by CryptProtectData.
                unsafe {
                    let _ = LocalFree(windows::Win32::Foundation::HLOCAL(output.pbData as _));
                }
            }
            result
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, StorageError> {
            if ciphertext.is_empty() {
                return Err(StorageError::Secret("empty DPAPI ciphertext".into()));
            }
            let mut input_bytes = ciphertext.to_vec();
            let input = blob_from(&mut input_bytes);
            let entropy = entropy_blob();
            let mut output = CRYPT_INTEGER_BLOB::default();
            // DPAPI chooses machine or user scope from the blob itself;
            // CRYPTPROTECT_LOCAL_MACHINE is only a CryptProtectData flag.
            // SAFETY: pointers reference valid buffers; DPAPI allocates output.pbData.
            unsafe {
                CryptUnprotectData(
                    &input,
                    None,
                    Some(&entropy),
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
            .map_err(|e| {
                StorageError::Secret(format!(
                    "DPAPI CryptUnprotectData failed: {e}; if this is a legacy user-scoped token file from an older agent build, re-run `ggclient-agent.exe provision` as administrator to write a machine-scoped token"
                ))
            })?;
            let result = if output.pbData.is_null() || output.cbData == 0 {
                Err(StorageError::Secret(
                    "DPAPI returned empty plaintext".into(),
                ))
            } else {
                // SAFETY: DPAPI guarantees pbData points to cbData bytes until LocalFree.
                Ok(
                    unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }
                        .to_vec(),
                )
            };
            if !output.pbData.is_null() {
                // SAFETY: frees memory allocated by CryptUnprotectData.
                unsafe {
                    let _ = LocalFree(windows::Win32::Foundation::HLOCAL(output.pbData as _));
                }
            }
            result
        }

        fn kind(&self) -> &'static str {
            "windows-dpapi"
        }
    }
}

#[cfg(not(windows))]
impl SecretProtector for DpapiProtector {
    fn protect(&self, _plaintext: &[u8]) -> Result<Vec<u8>, StorageError> {
        Err(StorageError::Secret(
            "Windows DPAPI is only available on Windows; use the gated dev fallback for Linux development".into(),
        ))
    }

    fn unprotect(&self, _ciphertext: &[u8]) -> Result<Vec<u8>, StorageError> {
        Err(StorageError::Secret(
            "Windows DPAPI is only available on Windows; use the gated dev fallback for Linux development".into(),
        ))
    }

    fn kind(&self) -> &'static str {
        "windows-dpapi-unavailable-on-this-os"
    }
}

#[cfg(test)]
mod tests {
    use ggclient_agent_storage::APP_ENTROPY;

    use super::*;

    #[test]
    fn non_windows_dpapi_is_explicitly_unsupported() {
        #[cfg(not(windows))]
        {
            let p = DpapiProtector::new();
            assert!(p.protect(b"x").is_err());
            assert!(p.unprotect(b"x").is_err());
            assert_eq!(p.kind(), "windows-dpapi-unavailable-on-this-os");
        }
        let _ = (APP_ENTROPY, DpapiProtector::new());
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use ggclient_agent_storage::{SecretProtector, APP_ENTROPY};
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    use super::*;

    fn legacy_user_scoped_protect(plaintext: &[u8]) -> Vec<u8> {
        let mut input_bytes = plaintext.to_vec();
        let input = CRYPT_INTEGER_BLOB {
            cbData: input_bytes.len() as u32,
            pbData: input_bytes.as_mut_ptr(),
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: APP_ENTROPY.len() as u32,
            pbData: APP_ENTROPY.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        // Mimics the pre-fix protector: no CRYPTPROTECT_LOCAL_MACHINE.
        unsafe {
            CryptProtectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
        .expect("legacy user-scoped CryptProtectData");
        let bytes =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        if !output.pbData.is_null() {
            unsafe {
                let _ = LocalFree(windows::Win32::Foundation::HLOCAL(output.pbData as _));
            }
        }
        bytes
    }

    #[test]
    fn protect_requests_machine_scope() {
        assert_eq!(
            imp::PROTECT_FLAGS & CRYPTPROTECT_LOCAL_MACHINE,
            CRYPTPROTECT_LOCAL_MACHINE
        );
        assert_eq!(
            imp::PROTECT_FLAGS & CRYPTPROTECT_UI_FORBIDDEN,
            CRYPTPROTECT_UI_FORBIDDEN
        );
    }

    #[test]
    fn machine_scoped_blob_roundtrips_without_plaintext() {
        let p = DpapiProtector::new();
        let token = b"ggdev_super_secret_token_value_1234567890";
        let ciphertext = p.protect(token).unwrap();
        assert_ne!(ciphertext, token);
        assert!(!ciphertext.windows(token.len()).any(|w| w == token));
        assert_eq!(p.unprotect(&ciphertext).unwrap(), token);
        assert!(p.protect(b"").is_err());
        assert!(p.unprotect(b"").is_err());

        let mut tampered = ciphertext;
        tampered[0] ^= 0xff;
        assert!(p.unprotect(&tampered).is_err());
    }

    #[test]
    fn legacy_user_scoped_blob_still_unprotects_for_same_user() {
        let p = DpapiProtector::new();
        let token = b"legacy_user_scoped_token_value_0987654321";
        let ciphertext = legacy_user_scoped_protect(token);
        assert_eq!(p.unprotect(&ciphertext).unwrap(), token);
    }
}
