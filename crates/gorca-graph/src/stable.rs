// SPDX-License-Identifier: GPL-3.0-or-later
//! GV-1 stable identity: [`StablePath::of`] computed in O(depth) by walking parents.

use crate::hash::{self, Key};
use crate::keys::GraphKeys;
use crate::privacy::node_explicit_redacted;
use crate::types::{NodeProvider, STABLE_PATH_MAX_DEPTH, StablePath, StableStep, SurfaceSig};

/// Hard bound on one parent walk (protects against a hostile provider cycle).
const MAX_WALK: u32 = 1 << 20;

#[derive(Copy, Clone, Default)]
struct RawStep {
    role: u16,
    index: u16,
    name_hash: u32,
    secret: bool,
}

impl StablePath {
    /// Compute the stable path of `id` inside `provider`'s tree using `keys.persistent()` for
    /// name hashes. Returns `None` if the root, the node or the parent chain is unavailable.
    ///
    /// The steps are the root-down path below the surface root (root itself is described by
    /// [`SurfaceSig`]), capped at the first 12 steps. A redacted node and every step below it
    /// carry a zero name hash. Redaction covers both the explicit GV-5 rules and the pre-order
    /// X-11 obvious-secret stream shared with the snapshot builder (a prompt/PEM window carried
    /// across siblings redacts covered steps and their subtrees).
    pub fn of<P: ?Sized + NodeProvider>(provider: &P, id: P::Id, keys: GraphKeys) -> Option<Self> {
        let root = provider.root()?;
        let key = keys.persistent();
        let privacy = provider.privacy();
        let x11 = provider.x11_covered();

        let mut root_info = RootInfo::default();
        let ok = provider.with_info(root, &mut |info| {
            root_info.role = info.role;
            let secret = node_explicit_redacted(info, privacy) || x11.contains(&root);
            root_info.secret = secret;
            root_info.name_hash = if secret {
                0
            } else {
                persistent_name_hash(key, info.name.unwrap_or(""))
            };
        });
        if !ok {
            return None;
        }

        let mut steps = [RawStep::default(); STABLE_PATH_MAX_DEPTH];
        let mut len = 0usize;
        let mut depth: u32 = 0;
        let mut cur = id;
        while cur != root {
            if depth >= MAX_WALK {
                return None;
            }
            let mut raw = RawStep::default();
            let mut got = false;
            let ok = provider.with_info(cur, &mut |info| {
                got = true;
                let secret = node_explicit_redacted(info, privacy) || x11.contains(&cur);
                let name = info.name.unwrap_or("");
                raw = RawStep {
                    role: info.role,
                    index: provider.sibling_index(cur),
                    name_hash: if secret {
                        0
                    } else {
                        persistent_step_hash(key, name)
                    },
                    secret,
                };
            });
            if !ok || !got {
                return None;
            }
            // Keep the root-most 12 steps: the newest ancestor goes to the front, dropping the
            // deepest step when the buffer is full.
            if len < STABLE_PATH_MAX_DEPTH {
                let mut i = len;
                while i > 0 {
                    steps[i] = steps[i - 1];
                    i -= 1;
                }
                steps[0] = raw;
                len += 1;
            } else {
                let mut i = STABLE_PATH_MAX_DEPTH - 1;
                while i > 0 {
                    steps[i] = steps[i - 1];
                    i -= 1;
                }
                steps[0] = raw;
            }
            depth = depth.saturating_add(1);
            cur = provider.parent(cur)?;
        }

        let mut out_steps = [StableStep::default(); STABLE_PATH_MAX_DEPTH];
        let mut redact = root_info.secret;
        for (i, raw) in steps[..len].iter().enumerate() {
            if raw.secret {
                redact = true;
            }
            out_steps[i] = StableStep {
                role: raw.role,
                index: raw.index,
                name_hash: if redact { 0 } else { raw.name_hash },
            };
        }
        let app = provider.app();
        Some(Self {
            app,
            surface: SurfaceSig {
                app,
                role: root_info.role,
                name_hash: root_info.name_hash,
            },
            depth: u8::try_from(depth.min(u32::from(u8::MAX))).unwrap_or(u8::MAX),
            steps: out_steps,
        })
    }

    /// Whether this path has no steps (it is the surface root itself).
    pub fn is_root(&self) -> bool {
        self.depth == 0
    }
}

#[derive(Default)]
struct RootInfo {
    role: u16,
    name_hash: u64,
    secret: bool,
}

/// Stable persistent name hash used by the builder and [`StablePath::of`].
pub(crate) fn persistent_name_hash(key: &Key, name: &str) -> u64 {
    hash::hash64(key, b"name", name.as_bytes())
}

/// Stable persistent name hash truncated to the `StableStep` width.
pub(crate) fn persistent_step_hash(key: &Key, name: &str) -> u32 {
    u32::try_from(persistent_name_hash(key, name) >> 32).unwrap_or(0)
}
