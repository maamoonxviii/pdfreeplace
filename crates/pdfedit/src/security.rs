//! Password tools: unlock with a known password, protect, remove restrictions.
//! Nothing here guesses a password. A file that needs an open password is only
//! ever opened with the password the user gives; a file that opens without one
//! (an owner password that only restricts printing, editing or copying) can be
//! saved without those restrictions.
use std::collections::BTreeMap;
use std::sync::Arc;

use lopdf::encryption::crypt_filters::{Aes256CryptFilter, CryptFilter};
use lopdf::{Document, EncryptionState, EncryptionVersion, Permissions};

use crate::pdf::{self, OpenError};

#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub encrypted: bool,
    /// it can't be opened without its password
    pub needs_password: bool,
    /// what the owner forbade: "print", "copy", "edit", "annotate", "fill", "assemble"
    pub restrictions: Vec<String>,
    /// "AES-256", "AES-128", "RC4"
    pub method: Option<String>,
}

fn restrictions(p: Permissions) -> Vec<String> {
    [
        (Permissions::PRINTABLE, "print"),
        (Permissions::COPYABLE, "copy"),
        (Permissions::MODIFIABLE, "edit"),
        (Permissions::ANNOTABLE, "annotate"),
        (Permissions::FILLABLE, "fill"),
        (Permissions::ASSEMBLABLE, "assemble"),
    ]
    .into_iter()
    .filter(|(f, _)| !p.contains(*f))
    .map(|(_, n)| n.to_string())
    .collect()
}

fn method(s: &EncryptionState) -> String {
    if s.revision() >= 5 {
        "AES-256".into()
    } else if s.version() == 4 {
        // the standard filter's method: AESV2 or V2 (RC4)
        format!("{:?}", s).contains("Aes128").then(|| "AES-128".to_string()).unwrap_or_else(|| "RC4".into())
    } else {
        "RC4".into()
    }
}

pub fn inspect(bytes: &[u8], password: Option<&str>) -> Info {
    let locked = matches!(pdf::open(bytes, None), Err(OpenError::NeedsPassword));
    match pdf::open(bytes, password) {
        Ok(d) => match &d.encryption_state {
            Some(s) => Info { encrypted: true, needs_password: locked, restrictions: restrictions(s.permissions()), method: Some(method(s)) },
            None => Info { encrypted: false, needs_password: false, restrictions: vec![], method: None },
        },
        Err(_) => Info { encrypted: true, needs_password: true, restrictions: vec![], method: None },
    }
}

fn opened(bytes: &[u8], password: Option<&str>) -> Result<Document, String> {
    pdf::open(bytes, password).map_err(|e| match e {
        OpenError::NeedsPassword => "This file needs its password.".to_string(),
        OpenError::WrongPassword if password.is_some_and(|p| !p.is_ascii()) => {
            "That password doesn't open this file. (Older PDFs can't use accented letters in passwords.)".into()
        }
        OpenError::WrongPassword => "That password doesn't open this file.".into(),
        OpenError::NotAPdf(m) => format!("This file isn't a readable PDF ({m})."),
    })
}

/// An unencrypted copy: no open password and no restrictions.
pub fn unlock(bytes: &[u8], password: Option<&str>) -> Result<Vec<u8>, String> {
    let mut d = opened(bytes, password)?;
    d.encryption_state = None;
    pdf::save(&mut d)
}

fn random(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    getrandom::fill(&mut v).expect("the system's random numbers");
    v
}

/// A copy that needs `new_password` to open (AES-256). With limits, the owner
/// password is random, so opening the file doesn't lift them.
pub fn protect(bytes: &[u8], current: Option<&str>, new_password: &str, allow_print: bool, allow_copy: bool, allow_edit: bool) -> Result<Vec<u8>, String> {
    if new_password.is_empty() {
        return Err("Type a new password.".into());
    }
    let mut d = opened(bytes, current)?;
    d.encryption_state = None;
    let mut p = Permissions::COPYABLE_FOR_ACCESSIBILITY;
    if allow_print {
        p |= Permissions::PRINTABLE | Permissions::PRINTABLE_IN_HIGH_QUALITY;
    }
    if allow_copy {
        p |= Permissions::COPYABLE;
    }
    if allow_edit {
        p |= Permissions::MODIFIABLE | Permissions::ANNOTABLE | Permissions::FILLABLE | Permissions::ASSEMBLABLE;
    }
    let limited = !(allow_print && allow_copy && allow_edit);
    let owner: String = if limited {
        random(24).iter().map(|b| (b'a' + b % 26) as char).collect()
    } else {
        new_password.to_string()
    };
    let key = random(32);
    let filter: Arc<dyn CryptFilter> = Arc::new(Aes256CryptFilter);
    let state = EncryptionState::try_from(EncryptionVersion::V5 {
        encrypt_metadata: true,
        crypt_filters: BTreeMap::from([(b"StdCF".to_vec(), filter)]),
        file_encryption_key: &key,
        stream_filter: b"StdCF".to_vec(),
        string_filter: b"StdCF".to_vec(),
        owner_password: &owner,
        user_password: new_password,
        permissions: p,
    })
    .map_err(|e| format!("the file couldn't be locked ({e})"))?;
    d.encryption_state = Some(state);
    pdf::save(&mut d)
}
