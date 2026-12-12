//! Identifiers validated at construction. None may contain `/`, `..` or a null byte:
//! they are used to build file paths on the node side.

use serde::{Deserialize, Deserializer, Serialize};
use std::fmt;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum IdError {
    #[error("invalid uid")]
    Uid,
    #[error("invalid transfer identifier")]
    Tid,
    #[error("invalid map or gate identifier")]
    Key,
}

macro_rules! id_type {
    ($name:ident, $check:path, $err:expr) => {
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            pub fn new(s: &str) -> Result<Self, IdError> {
                if $check(s) {
                    Ok(Self(s.to_owned()))
                } else {
                    Err($err)
                }
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let s = String::deserialize(d)?;
                $name::new(&s).map_err(serde::de::Error::custom)
            }
        }
    };
}

/// DayZ UID (`Players.UID` key): URL-safe base64 (`-`, `_`, `=`), as observed in
/// real `players.db` files (44 characters). 64 characters maximum to be safe.
fn uid_ok(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'=' | b'-' | b'_'))
        && !s.starts_with('=')
}

/// Transfer identifier: 32 lowercase hexadecimal characters (128 random bits).
fn tid_ok(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Config key (map, gate): `[a-z0-9_]`, 1 to 32 characters.
fn key_ok(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
}

id_type!(Uid, uid_ok, IdError::Uid);
id_type!(Tid, tid_ok, IdError::Tid);
id_type!(MapId, key_ok, IdError::Key);
id_type!(GateId, key_ok, IdError::Key);

impl Tid {
    /// Builds a tid from 16 random bytes (supplied by the caller, e.g. /dev/urandom).
    pub fn from_bytes(b: [u8; 16]) -> Self {
        Self(b.iter().map(|x| format!("{x:02x}")).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uid_accepts_dayz_base64() {
        assert!(Uid::new("Ab3dEfGhIjKlMnOpQrStUvWxYz0123456789-_-abcd=").is_ok());
    }

    #[test]
    fn uid_refuses_paths_and_empty() {
        for bad in ["", "../x", "a/b", "a+b", "a\0b", "=abc", "\u{e9}", &"a".repeat(65)] {
            assert_eq!(Uid::new(bad), Err(IdError::Uid), "{bad:?}");
        }
    }

    #[test]
    fn tid_strict() {
        let t = Tid::from_bytes([0xab; 16]);
        assert_eq!(t.as_str().len(), 32);
        assert!(Tid::new(t.as_str()).is_ok());
        assert!(Tid::new("ABABABABABABABABABABABABABABABAB").is_err());
        assert!(Tid::new("abab").is_err());
    }

    #[test]
    fn config_key() {
        assert!(MapId::new("chernarus").is_ok());
        assert!(MapId::new("Chernarus").is_err());
        assert!(GateId::new("porte-1").is_err());
    }

    #[test]
    fn valid_deserialisation() {
        let ok: Result<Uid, _> = serde_json::from_str("\"abc=\"");
        assert!(ok.is_ok());
        let ko: Result<Uid, _> = serde_json::from_str("\"../etc\"");
        assert!(ko.is_err());
    }
}
