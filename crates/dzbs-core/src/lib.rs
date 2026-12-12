//! Types shared by DZBridgeSystem: transfer states, validated identifiers, configuration, integrity.

pub mod config;
pub mod ids;
pub mod protocol;
pub mod state;

pub use ids::{GateId, MapId, Tid, Uid};
pub use state::{FailReason, TransferState};

/// Hexadecimal SHA-256, for the journal only. A copy's validity is decided
/// by byte-for-byte comparison (see `same_bytes`), never by the hash alone.
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// Strict content equality: the validity criterion of a copy.
pub fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a == b
}

#[cfg(test)]
mod tests {
    #[test]
    fn sha256_vecteur_connu() {
        assert_eq!(
            super::sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
