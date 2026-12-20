// SPDX-License-Identifier: GPL-3.0-or-later
//! Key material for GV-1 and GV-5.
//!
//! A [`GraphKeys`] pair holds the **persistent** resolution key (stable `StablePath` hashes
//! across gorca restarts; lives in the daemon state directory, mode 600, never logged) and the
//! **per-run** export key (every hash placed in `NodeFeatures` or an export).
//!
//! The process-wide default is installed by the daemon from its state directory. Tests and
//! adapters that need determinism pass [`GraphKeys`] explicitly.

use std::io::Read as _;
use std::sync::{LazyLock, RwLock};

use crate::hash::{self, Key};

/// Persistent and per-run key pair. `Debug` never prints key material.
#[derive(Copy, Clone, Eq, PartialEq)]
pub struct GraphKeys {
    persistent: Key,
    per_run: Key,
}

impl std::fmt::Debug for GraphKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GraphKeys(..)")
    }
}

/// A fresh random key from `/dev/urandom` (clock/pid fallback if it cannot be read).
pub fn random_key() -> Key {
    let mut b = [0u8; 16];
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .is_err()
    {
        let t = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let a = (&raw const b as usize as u128).rotate_left(37);
        let x = t ^ a ^ u128::from(std::process::id());
        b = x.to_le_bytes();
        b[0] ^= b[8];
    }
    b
}

/// Lowercase hex of a key (state-file storage only; never log).
pub fn key_to_hex(key: &Key) -> String {
    hash::hex_key(key)
}

/// Parse 32 lowercase/uppercase hex digits into a key.
pub fn key_from_hex(s: &str) -> Option<Key> {
    hash::parse_key_hex(s)
}

impl GraphKeys {
    /// Random persistent and per-run keys.
    pub fn random() -> Self {
        let persistent = random_key();
        let mut per_run = random_key();
        if per_run == persistent {
            per_run = random_key();
        }
        Self {
            persistent,
            per_run,
        }
    }

    /// Keys from explicit bytes (tests, adapters).
    pub fn from_parts(persistent: Key, per_run: Key) -> Self {
        Self {
            persistent,
            per_run,
        }
    }

    /// A fixed persistent key with a fresh random per-run key (simulated restart).
    pub fn from_persistent(persistent: Key) -> Self {
        Self {
            persistent,
            per_run: random_key(),
        }
    }

    pub const fn persistent(&self) -> &Key {
        &self.persistent
    }

    pub const fn per_run(&self) -> &Key {
        &self.per_run
    }

    /// The process-wide keys installed by [`set_process_keys`].
    pub fn process_keys() -> Self {
        process_keys()
    }
}

static PROCESS_KEYS: LazyLock<RwLock<GraphKeys>> =
    LazyLock::new(|| RwLock::new(GraphKeys::random()));

/// Install the process-wide keys (daemon startup from its state directory, tests).
pub fn set_process_keys(keys: GraphKeys) {
    *PROCESS_KEYS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = keys;
}

/// The current process-wide keys. `StablePath` adapters use these by default.
pub fn process_keys() -> GraphKeys {
    *PROCESS_KEYS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_keys_differ_and_hex_round_trips() {
        let a = GraphKeys::random();
        let b = GraphKeys::random();
        assert_ne!(a.persistent(), b.persistent());
        assert_ne!(a.per_run(), a.persistent());
        assert_eq!(
            key_from_hex(&key_to_hex(a.persistent())),
            Some(*a.persistent())
        );
        assert_eq!(key_from_hex("nope"), None);
    }

    #[test]
    fn debug_hides_key_material() {
        let k = GraphKeys::from_parts([0xab; 16], [0xcd; 16]);
        let s = format!("{k:?}");
        assert_eq!(s, "GraphKeys(..)");
    }

    #[test]
    fn process_keys_round_trip() {
        let old = process_keys();
        let k = GraphKeys::from_parts([3; 16], [4; 16]);
        set_process_keys(k);
        assert_eq!(process_keys(), k);
        set_process_keys(old);
    }
}
