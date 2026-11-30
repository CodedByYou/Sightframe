//! Sealing the app's stored copies of files (history snapshots, tracked
//! folder checkpoints, unsaved drafts) on Windows, so passwords and keys in
//! them are not readable from the files alone (a copied or backed-up
//! profile, an old password still in an old version).
//!
//! - Windows: each copy is sealed with DPAPI for the signed-in account. No
//!   key file to lose or to race over, no prompt; only this account on this
//!   computer can open it (a password reset by an administrator, unlike a
//!   change by the user, loses that). Checked with one round trip first; if
//!   it fails, copies are stored as they are and the app says so.
//! - Elsewhere (macOS: the disk's own encryption covers it), portable mode
//!   (data next to the program, made to move between computers) and probe
//!   runs: not sealed.
//!
//! A sealed copy starts with [`MAGIC`] (a NUL first: stored files are text,
//! which never starts with one), so copies written before sealing existed
//! still read as they are.

use std::sync::{Arc, OnceLock};

/// Marks a sealed copy; the byte after it says how.
pub const MAGIC: &[u8; 8] = b"\0SFSEAL1";
const DPAPI: u8 = b'D';
const TESTING: u8 = b'T';

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("{0}")]
    CannotOpen(String),
    #[error("could not seal it: {0}")]
    CannotSeal(String),
}

pub enum Vault {
    /// Copies are stored as they are.
    Plain { why: &'static str },
    #[cfg(windows)]
    Dpapi,
    /// Not encryption: a reversible scramble under a one-byte key, so the
    /// sealing paths (names, migration, unreadable copies) run in tests and
    /// probe runs on any computer. Never chosen for the user's data.
    Testing(u8),
    /// Sealing was wanted but its key could not be had: copies are stored as
    /// they are, and sealed ones cannot be opened.
    Unavailable(String),
}

impl Vault {
    pub fn plain() -> Self {
        Vault::Plain { why: "not sealed" }
    }

    /// Whether new copies are sealed.
    pub fn seals(&self) -> bool {
        !matches!(self, Vault::Plain { .. } | Vault::Unavailable(_))
    }

    /// Why copies are not sealed, if they are not.
    pub fn not_sealing_because(&self) -> Option<String> {
        match self {
            Vault::Plain { why } => Some((*why).to_string()),
            Vault::Unavailable(e) => Some(e.clone()),
            _ => None,
        }
    }

    /// `plain` as stored: sealed when this vault seals.
    pub fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, VaultError> {
        match self {
            Vault::Plain { .. } | Vault::Unavailable(_) => Ok(plain.to_vec()),
            #[cfg(windows)]
            Vault::Dpapi => {
                let body = dpapi::protect(plain).map_err(VaultError::CannotSeal)?;
                Ok([&MAGIC[..], &[DPAPI], &body].concat())
            }
            Vault::Testing(key) => Ok([&MAGIC[..], &[TESTING, *key], &plain.iter().map(|b| b ^ key).collect::<Vec<_>>()].concat()),
        }
    }

    /// A stored copy's bytes: unsealed if it was sealed, as it is otherwise.
    pub fn open(&self, stored: &[u8]) -> Result<Vec<u8>, VaultError> {
        let Some(rest) = stored.strip_prefix(&MAGIC[..]) else {
            return Ok(stored.to_vec());
        };
        let (how, body) = rest.split_first().ok_or_else(|| VaultError::CannotOpen("it is cut short".into()))?;
        match (*how, self) {
            #[cfg(windows)]
            (DPAPI, _) => dpapi::unprotect(body).map_err(|e| VaultError::CannotOpen(format!("Windows could not open it for this account: {e}"))),
            (TESTING, Vault::Testing(key)) => match body.split_first() {
                Some((k, rest)) if k == key => Ok(rest.iter().map(|b| b ^ key).collect()),
                _ => Err(VaultError::CannotOpen("it was sealed for another account or computer".into())),
            },
            #[cfg(not(windows))]
            (DPAPI, _) => Err(VaultError::CannotOpen("it was sealed on Windows".into())),
            _ => Err(VaultError::CannotOpen("its key is not available here".into())),
        }
    }

    /// The test vault, its key byte kept in `path` (probe runs' own session
    /// folder only, never the user's data).
    pub fn from_key_file(path: &std::path::Path) -> Self {
        let key = match std::fs::read(path).ok().and_then(|b| b.first().copied()) {
            Some(k) => k,
            None => {
                let mut k = [0u8; 1];
                let _ = getrandom::fill(&mut k);
                let k = k[0] | 1; // never 0 (no scramble)
                if std::fs::write(path, [k]).is_err() {
                    return Vault::Unavailable("the test key could not be kept".into());
                }
                k
            }
        };
        Vault::Testing(key)
    }

    /// Why sealing was wanted but cannot be done now, if so.
    pub fn unavailable(&self) -> Option<&str> {
        match self {
            Vault::Unavailable(e) => Some(e),
            _ => None,
        }
    }

    /// The vault for this user's own data folder.
    pub fn for_user() -> Self {
        if std::env::var_os("NOTEPADPRO_STARTUP_PROBE").is_some() {
            return Vault::Plain { why: "probe run" };
        }
        if crate::paths::portable_root().is_some() {
            return Vault::Plain { why: "portable mode: the data folder is meant to move between computers" };
        }
        #[cfg(windows)]
        {
            // One round trip first: DPAPI can fail (no loaded profile).
            let probe = b"Sightframe";
            match dpapi::protect(probe).and_then(|s| dpapi::unprotect(&s)) {
                Ok(back) if back == probe => Vault::Dpapi,
                Ok(_) => Vault::Unavailable("Windows did not give back what it sealed".into()),
                Err(e) => Vault::Unavailable(format!("Windows cannot seal for this account now ({e})")),
            }
        }
        #[cfg(not(windows))]
        {
            Vault::Plain { why: "sealed on Windows only" }
        }
    }
}

/// The user's vault, found once (on first use, or by [`warm`] off the main
/// thread).
pub fn user() -> Arc<Vault> {
    static USER: OnceLock<Arc<Vault>> = OnceLock::new();
    USER.get_or_init(|| Arc::new(Vault::for_user())).clone()
}

/// Find the user's vault in the background (DPAPI's first call loads the
/// account's keys), so the first snapshot does not wait for it.
pub fn warm() {
    std::thread::spawn(|| {
        user();
    });
}

/// Whether `stored` is a sealed copy.
pub fn is_sealed(stored: &[u8]) -> bool {
    stored.starts_with(&MAGIC[..])
}

/// The file name ending of a sealed copy. Sealed copies are never under the
/// plain name, so a Sightframe from before sealing, which would hand their
/// bytes back as the file (and a restore would write them into the site),
/// finds nothing there instead.
pub const SEALED_EXT: &str = "sealed";

#[derive(Debug, thiserror::Error)]
pub enum StoredError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("this version cannot be read here: {0}")]
    Sealed(#[from] VaultError),
}

/// A folder of stored versions, each named by the SHA-256 of its content:
/// `<name>.sealed` when sealed, `<name>` when stored before sealing.
pub struct Blobs<'a> {
    pub dir: &'a std::path::Path,
    pub vault: &'a Vault,
}

impl Blobs<'_> {
    fn plain_path(&self, name: &str) -> std::path::PathBuf {
        self.dir.join(name)
    }

    fn sealed_path(&self, name: &str) -> std::path::PathBuf {
        self.dir.join(format!("{name}.{SEALED_EXT}"))
    }

    pub fn exists(&self, name: &str) -> bool {
        self.sealed_path(name).exists() || self.plain_path(name).exists()
    }

    /// Store `plain` as `name` (sealed when the vault seals).
    pub fn write(&self, name: &str, plain: &[u8]) -> Result<(), StoredError> {
        if self.vault.seals() {
            crate::write_private(&self.sealed_path(name), &self.vault.seal(plain)?)?;
        } else {
            crate::write_private(&self.plain_path(name), plain)?;
        }
        Ok(())
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>, StoredError> {
        match std::fs::read(self.sealed_path(name)) {
            Ok(stored) => Ok(self.vault.open(&stored)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(self.vault.open(&std::fs::read(self.plain_path(name))?)?),
            Err(e) => Err(e.into()),
        }
    }

    pub fn remove(&self, name: &str) {
        let _ = std::fs::remove_file(self.sealed_path(name));
        let _ = std::fs::remove_file(self.plain_path(name));
    }

    /// Seal every version stored plain whose content `matches` its name:
    /// the sealed copy is written and opened back to the same bytes before
    /// the plain one is removed. Returns how many.
    pub fn seal_plain(&self, matches: impl Fn(&str, &[u8]) -> bool) -> std::io::Result<usize> {
        if !self.vault.seals() {
            return Ok(0);
        }
        let mut sealed = 0;
        let Ok(list) = std::fs::read_dir(self.dir) else { return Ok(0) };
        for e in list.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.len() != 64 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
                continue; // sealed already, a temp file, a lock
            }
            let Ok(plain) = std::fs::read(e.path()) else { continue };
            if is_sealed(&plain) || !matches(&name, &plain) {
                continue;
            }
            let Ok(stored) = self.vault.seal(&plain) else { continue };
            if self.vault.open(&stored).ok().as_deref() != Some(plain.as_slice()) {
                continue;
            }
            crate::write_private(&self.sealed_path(&name), &stored)?;
            std::fs::remove_file(e.path())?;
            sealed += 1;
        }
        Ok(sealed)
    }
}

#[cfg(windows)]
mod dpapi {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    const ENTROPY: &[u8] = b"Sightframe stored copy";

    fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 }
    }

    fn call(input: &[u8], protect: bool) -> Result<Vec<u8>, String> {
        let (inb, entropy) = (blob(input), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        // SAFETY: the input blobs point at live slices for the call; the
        // output is copied and then freed with LocalFree, as documented.
        unsafe {
            let ok = if protect {
                CryptProtectData(&inb, std::ptr::null(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&inb, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error().to_string());
            }
            let v = if out.pbData.is_null() || out.cbData == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec()
            };
            if !out.pbData.is_null() {
                LocalFree(out.pbData as _);
            }
            Ok(v)
        }
    }

    pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
        call(plain, true)
    }

    pub fn unprotect(body: &[u8]) -> Result<Vec<u8>, String> {
        call(body, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_vault() -> Vault {
        #[cfg(windows)]
        return Vault::Dpapi;
        #[allow(unreachable_code)]
        Vault::Testing(0x5a)
    }

    #[test]
    fn sealed_copies_open_and_old_plain_ones_still_read() {
        let v = test_vault();
        let secret = b"Server=sql01;Password=Hunter2;";
        let stored = v.seal(secret).unwrap();
        if v.seals() {
            assert!(is_sealed(&stored));
            assert!(!stored.windows(7).any(|w| w == b"Hunter2"), "the secret is not in the stored bytes");
        }
        assert_eq!(v.open(&stored).unwrap(), secret);
        // Written before sealing existed: read as it is.
        assert_eq!(v.open(b"{ \"a\": 1 }").unwrap(), b"{ \"a\": 1 }");
        // Empty files too.
        assert_eq!(v.open(&v.seal(b"").unwrap()).unwrap(), b"");
    }

    #[test]
    fn a_copy_that_will_not_open_says_so() {
        let v = test_vault();
        if !v.seals() {
            return;
        }
        // DPAPI checks what it opens (the test scramble does not).
        #[cfg(windows)]
        {
            let mut stored = v.seal(b"text").unwrap();
            let last = stored.len() - 1;
            stored[last] ^= 1;
            assert!(v.open(&stored).is_err(), "a changed copy is refused, not returned wrong");
        }
        assert!(v.open(&MAGIC[..]).is_err(), "cut short");
        let other = Vault::Testing(0x33);
        assert!(other.open(&Vault::Testing(0x5a).seal(b"x").unwrap()).is_err(), "another key does not open it");
        let none = Vault::Unavailable("locked".into());
        assert!(none.open(&Vault::Testing(0x5a).seal(b"x").unwrap()).is_err());
        assert_eq!(none.seal(b"x").unwrap(), b"x", "without its key, copies are kept as they are");
    }
}
