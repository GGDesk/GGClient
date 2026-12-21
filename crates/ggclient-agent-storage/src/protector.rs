use crate::StorageError;

/// Fixed application entropy shared with the Windows DPAPI protector.
pub const APP_ENTROPY: &[u8] = b"GGClient.Agent.DeviceToken.v1";

/// Protects and unprotects secret bytes for at-rest storage.
///
/// Production on Windows uses machine-scoped DPAPI
/// (`CRYPTPROTECT_LOCAL_MACHINE`, fixed app entropy) so the LocalSystem
/// service can decrypt a token written during administrator provisioning.
/// The implementation lives in `ggclient-platform-windows`; the Linux dev
/// fallback is compiled only for tests or with the `dev-secret-file` feature.
pub trait SecretProtector: Send + Sync {
    fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, StorageError>;
    fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, StorageError>;
    fn kind(&self) -> &'static str;
}

/// Determines whether a ciphertext blob carries the dev-fallback marker.
pub fn is_dev_ciphertext(ciphertext: &[u8]) -> bool {
    ciphertext.starts_with(DEV_MAGIC)
}

const DEV_MAGIC: &[u8; 8] = b"GGDEV1\0\0";

#[cfg(any(test, feature = "dev-secret-file"))]
pub use dev_fallback::DevFallbackProtector;

/// Linux/dev-only reversible obfuscation, never a production protection path.
///
/// It exists so portable tests and Linux console development can exercise the
/// storage flow. Output is 0600 at the file layer and never contains the
/// plaintext token bytes, but this is **not** cryptographic secrecy: use DPAPI
/// on Windows for production.
#[cfg(any(test, feature = "dev-secret-file"))]
mod dev_fallback {
    use std::sync::atomic::{AtomicBool, Ordering};

    use sha2::{Digest, Sha256};

    use super::{SecretProtector, APP_ENTROPY, DEV_MAGIC};
    use crate::StorageError;

    static WARNED: AtomicBool = AtomicBool::new(false);

    #[derive(Debug, Default, Clone, Copy)]
    pub struct DevFallbackProtector;

    impl DevFallbackProtector {
        pub fn new() -> Self {
            if !WARNED.swap(true, Ordering::SeqCst) {
                tracing::warn!(
                    "WARNING: dev-secret-file protector is active; this is Linux dev/test only and not production credential protection"
                );
            }
            Self
        }
    }

    fn keystream(key: &[u8], len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let mut counter: u64 = 0;
        while out.len() < len {
            let mut h = Sha256::new();
            h.update(key);
            h.update(counter.to_le_bytes());
            let block = h.finalize();
            out.extend_from_slice(&block);
            counter = counter.wrapping_add(1);
        }
        out.truncate(len);
        out
    }

    fn dev_key() -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(b"GGClient dev-secret-file fallback v1");
        h.update(APP_ENTROPY);
        h.finalize().into()
    }

    impl SecretProtector for DevFallbackProtector {
        fn protect(&self, plaintext: &[u8]) -> Result<Vec<u8>, StorageError> {
            if plaintext.is_empty() {
                return Err(StorageError::Secret(
                    "refusing to protect empty secret".into(),
                ));
            }
            let key = dev_key();
            let stream = keystream(&key, plaintext.len());
            let mut out = Vec::with_capacity(DEV_MAGIC.len() + plaintext.len());
            out.extend_from_slice(DEV_MAGIC);
            out.extend(plaintext.iter().zip(stream).map(|(p, k)| p ^ k));
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8]) -> Result<Vec<u8>, StorageError> {
            if ciphertext.len() <= DEV_MAGIC.len() || !ciphertext.starts_with(DEV_MAGIC) {
                return Err(StorageError::Secret(
                    "dev-protected token has invalid format".into(),
                ));
            }
            let body = &ciphertext[DEV_MAGIC.len()..];
            let key = dev_key();
            let stream = keystream(&key, body.len());
            Ok(body.iter().zip(stream).map(|(c, k)| c ^ k).collect())
        }

        fn kind(&self) -> &'static str {
            "dev-secret-file"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_protector_roundtrips_without_plaintext_in_ciphertext() {
        let p = DevFallbackProtector::new();
        let token = b"ggdev_super_secret_token_value_1234567890";
        let ciphertext = p.protect(token).unwrap();
        assert!(!ciphertext.windows(token.len()).any(|w| w == token));
        assert_ne!(ciphertext, token);
        assert!(is_dev_ciphertext(&ciphertext));
        assert_eq!(p.unprotect(&ciphertext).unwrap(), token);
        assert!(p.protect(&[]).is_err());
        assert!(p.unprotect(b"short").is_err());
    }

    #[test]
    fn dev_protector_rejects_tampered_format() {
        let p = DevFallbackProtector::new();
        let good = p.protect(b"secret").unwrap();
        let mut bad = good;
        bad[0] ^= 0xff;
        assert!(p.unprotect(&bad).is_err());
    }
}
