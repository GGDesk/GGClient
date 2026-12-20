//! Windows DPAPI credential protection (`CryptProtectData`/`CryptUnprotectData`)
//! with fixed application entropy. The implementation is cfg(windows); on
//! Linux it compiles but returns an explicit unsupported error so the portable
//! crates can be built/tested with the gated dev fallback instead.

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
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    use super::DpapiProtector;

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
                    CRYPTPROTECT_UI_FORBIDDEN,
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
            .map_err(|e| StorageError::Secret(format!("DPAPI CryptUnprotectData failed: {e}")))?;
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
