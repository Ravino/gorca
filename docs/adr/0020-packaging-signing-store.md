# ADR-0020: Packaging, signing and local catalog for plugins, extensions and weight packs

- **Status:** **Accepted** (r2, 2026-12-24; as-built notes in §8). Prerequisite for Block
  0.9.0 slice 0.9d (release candidate product work, ADR-0039 §8; plan report §5.3). Accepted by
  the orchestrator as the packaging/signing/store ownership design for the 0.9.0 RC; §8 records
  what landed (0.9d0 weights `verify` format fix, advisory plugin-hints runtime) and what remains
  backlog for a later release (minisign signatures, `.gorca-addon` archive, local signed catalog,
  trust-file v2, system weights path, owner key ceremony). Companion to ADR-0012 (Debian
  packages, apt repository signing and release compliance); slice details in
  `docs/reports/2026-12-24-architect-block09d-plan.md`.
- **Date:** 2026-12-24
- **Deciders:** architect (formats, trust model, update lifecycle, no-network policy); owner for
  the open questions in §6 (key generation/custody, whether third-party signatures are required
  in 0.9, remote store timing, weights pack distribution).
- **Amends:** ADR-0026 §2.7 (T2 pins and T3 tiers unchanged; store/signatures now defined),
  ADR-0031 §2.2–§2.3 (adds `.gorca-addon` distribution archive, signature fields and trust-file
  version 2), ADR-0039 §6.2 (weight-pack distribution, detached signatures, system weights
  path). Related: ADR-0012, ADR-0013, ADR-0019, ADR-0024, ADR-0028.
- **Related:** `docs/design/extensions.md`, `docs/guide/writing-a-plugin.md`,
  `docs/user-guide/adaptive-layers.md`, `docs/status.md` (plugins experimental, store/signing
  Phase 4), `tools/build-plugins.sh`, `crates/gorca-daemon/src/weights.rs`,
  `crates/gorca-content/src/weights.rs`, `crates/gorca-plugin-host/src/{trust_store,local}.rs`.

## 0. Changelog

| Rev | Date | Change |
|---|---|---|
| r1 | 2026-12-24 | Proposed. `.gorca-addon` deterministic archive + PD-1 digest signatures (minisign/Ed25519, detached over the digest), trust-file v2 informational signer field, unchanged T2 pins and T3 digest trust, weight packs `gorca.weights.v1/v2` with detached signatures and verified system path, local signed catalog only (no remote store, no network), update/revocation lifecycle, owner key custody, weights `verify` format-label fix. |
| r2 | 2026-12-24 | Accepted for the 0.9.0 RC as the signing/store design: 0.9d0 weights `verify` v2 format-label fix and advisory plugin-hints runtime landed; signatures/archive/catalog/trust-v2/system weights path and the owner key ceremony are not implemented in 0.9.0 (§8); 0.9d4 audit moved to backlog. |

## 1. Context

### 1.1 What exists on `main` at 0.8.1 (verified)

| Area | State | Evidence |
|---|---|---|
| Plugin package format | **Directory layout**, closed (manifest, component, i18n catalogs, LICENSE/README); T3 under `$XDG_DATA_HOME/gorca/plugins/<id>/`; T2 under `/usr/lib/gorca/addons/<id>/`; atomic install via staging + rename exchange; files read once and digested | ADR-0031 §2.2 |
| Package digest | PD-1 = SHA-256 over `gorca-package-v1` + sorted paths, lengths and per-file SHA-256; independent of mtime/mode/order; one function for T2 and T3 | ADR-0031 §2.2.3 |
| Trust | T2: compiled `plugins/pins.txt` sha256 list; mismatch refuses, never demotes. T3: user-written `~/.config/gorca/plugin-trust.toml` (`version = 1`) pins the full package digest and manifest hash, plus `level`, `enabled`, `consent`; no code runs before `Trusted → Active` | ADR-0026 §2.7; ADR-0031 §2.3 |
| Signatures / store | **None.** ADR-0026 says "Store and signatures are ADR-0020 (Phase 4)"; `.gorca-addon` is mentioned as the sideloaded artifact name but no archive format, signature or index is implemented | ADR-0026 §2.7; `docs/status.md` |
| First-party plugins | `gorca.system-scopes` (data package K0, always loaded, fails closed), `gorca.telegram-web`; built as WASM components by `tools/build-plugins.sh` into `plugins/dist/<id>/` with `plugins/pins.txt` compiled into the daemon | `plugins/`, `tools/build-plugins.sh` |
| Extensions | First-party WASM extensions `ext-gnome-shell`, `ext-vte` built with `cargo xtask build-ext` into `target/<profile>/extensions/`; interface `gorca:ext@0.5.0`; no third-party extension distribution (third parties use plugins) | `extensions/`, `docs/design/extensions.md` |
| Weight packs | `gorca.weights.v1` (and v2 in 0.9c) single binary file: `GWGT` magic, format version, header JSON (pack id/version, operator, encoders, contracts, corpus id+sha256, seed, script/git id, licence, provenance note, tensors, similarity), aligned f32 tensors, trailing sha256; hard cap 64 MiB (own ≤ 16 MiB); loaded from `$XDG_DATA_HOME/gorca/weights/gorca-weights-v1.gwgt`; Degtyar adapter kind external; no signature, no fetch | ADR-0039 §6.2; `crates/gorca-content/src/weights.rs` |
| Weights CLI | `gorca weights verify [PATH] [--json]` verifies internal metadata only; **bug:** prints constant `WEIGHTS_VERSION` (`gorca.weights.v1`) as `format` in text and JSON even for a v2 pack | `crates/gorca-daemon/src/weights.rs:68-73,141-143` |
| Network | No runtime network for plugins, weights, updates or telemetry | ADR-0031 §2.7; `xtask secret`/env rules |
| Same-user threat model | Same-user processes can edit trust files and present trees; pins/signatures stop accidental/silent replacement, not a determined same-user adversary | ADR-0026 §2.7; ADR-0031 §2.3.1 TR-3 |
| Third-party wildcard | Third-party site manifests require exact hosts; wildcards deferred with a store and PSL policy | ADR-0031 MV-1 |

### 1.2 Constraints

- **No network by default** is a product invariant (local-project-instructions.md, ADR-0031 §2.7, ADR-0039 §6.2):
  installing a plugin, trusting it, verifying a weight pack and updating must not open sockets.
- **T2 pinning is stronger than any key** and must stay so: a compromised or rotated signing key
  must never let a plugin gain first-party reserved ids, system scopes or T2 tier.
- **Package digests are content-addressed** and already the trust root for local packages; a
  signature must fit that model, not replace it or tie trust to one archive encoding.
- **Weights format is frozen** at v1/v2 by ADR-0039 §6.2: adding an embedded signature block
  would break versions/offets, so signatures must be detached.
- **Owner release model:** tags, keys and publication are owner actions; no secret belongs in the
  repository or CI by default (`docs/release/process.md`).
- **Prior art:** NVDA's add-on store relies on an online index with a dedicated client and
  signing model; gorca's local-alpha model does not need a server, and a store without a clear
  revocation, provenance and PSL policy would be worse than none (ADR-0031 MV-1). minisign
  (Ed25519 + BLAKE2b prehash) is a small, auditable, verify-only dependency in Rust; OpenPGP is
  needed for apt (ADR-0012) but heavy for data artifacts.

## 2. Decision

### 2.1 Artifact classes and formats

| Artifact | Installed/transport form | Trust root | Signature |
|---|---|---|---|
| First-party plugin (T2) | Directory under `/usr/lib/gorca/addons/<id>/`, shipped by the `gorca` Debian package or bundle | Compiled `plugins/pins.txt` (PD-1) | None individually; apt repository signature (ADR-0012) + pins. Reference `.gorca-addon` copies may be published as release assets and signed for inspection |
| Local third-party plugin (T3) | Canonical directory under `$XDG_DATA_HOME/gorca/plugins/<id>/`; accepted as directory or **`.gorca-addon`** archive | User trust record pinning PD-1 (ADR-0031 TR-1) | Optional detached minisign over the PD-1 digest; invalid signature always refuses |
| Weight pack (own, v1/v2) | `.gwgt` file; user file in `$XDG_DATA_HOME/gorca/weights/`; first-party packs optionally from root-owned `/usr/lib/gorca/weights/` | Internal format/sha256/dims/contracts + trusted signature for shipped packs | Detached `.minisig` over the pack's sha256 with domain prefix; system packs require valid signature; user packs may be unsigned (explicit user action) |
| External Degtyar adapter pack | User file in `$XDG_DATA_HOME/gorca/weights/` | User choice + header provenance/licence + internal checksum | Normally absent/unsigned; verified if signed by a trusted key; never redistributed |
| First-party WASM extension | Directory under `/usr/lib/gorca/extensions/<ext>/` (or bundle), shipped with the daemon | apt signature + package build; WIT compatibility check at load | None individually; no third-party extension install path in 0.9 |

**`.gorca-addon` archive.** A POSIX tar (ustar, sorted relative paths, uid/gid 0, mtime 0, modes
0644/0755, directory entries explicit) compressed with zstd, containing exactly the closed
ADR-0031 §2.2.2 layout (`manifest.toml`, `plugin.wasm` or data package files, optional
`i18n/<lang>.msg`, `LICENSE*`, `README*`). Because the package digest (PD-1) is computed over the
unpacked tree, archive bytes are a transport envelope, not the signed identity: recompressing an
archive does not change validity, repacking cannot forge content, and the digest is the unit a
catalog, trust record or signature refers to.

**Install/extract rules (extends PK-3/PK-4/PK-5):**

- Archive decompression and extraction are bounded: the package total cap is 16 MiB
  (ADR-0031 PK-4) with catalogs 256 KiB each; compressed input is capped (≤ 16 MiB), decompressed
  total is capped at 16 MiB and entry count at 64, with a hard decompression cap before writing
  (reject a frame/header claiming more; the zstd content size is checked when present). Unknown
  entry types (symlink, hardlink, device, FIFO, socket), absolute paths, `..`, duplicate paths,
  non-UTF-8 paths and paths outside the closed layout refuse the whole archive before commit.
- Extraction targets `$XDG_DATA_HOME/gorca/plugins/.staging-<random>/`, files opened with
  `O_NOFOLLOW` relative to the staging directory; the directory itself is then validated by the
  same single-read PD-1 function (PK-5), the manifest is validated (MV-1..MV-7), and only then
  is the package atomically swapped in (PK-3). A partial extraction is removed on any error.
- The CLI accepts either a directory (`gorca plugin install <dir>`) or an archive
  (`gorca plugin install <file.gorca-addon>`); both end in the same state machine.
- `gorca plugin build` gains an archive output; archive determinism is verified in tests
  (two builds byte-identical; digest over tree equal for directory and extracted archive).

**Weight pack distribution.** Format v1/v2 and limits unchanged (64 MiB hard cap, 16 MiB own
target, no code/executable content). A qualified first-party pack, when one exists, is installed
by an optional package into `/usr/lib/gorca/weights/<id>.gwgt` with `<id>.gwgt.minisig`; the
daemon search order becomes explicit CLI path → `$XDG_DATA_HOME/gorca/weights/` (user) →
`/usr/lib/gorca/weights/` (root-owned system). System packs are loaded only with a valid
signature from an embedded/trusted key; user-installed packs are explicit user action and may be
unsigned. The runtime flag (`experimental.learned_weights`) remains off by default; a pack that
fails any check falls back to the closed-form path with one diagnostics entry and no spoken
change. No non-qualified pack ships in 0.9 (see §6 Q4).

### 2.2 Signing keys and trust model

**Signature primitive.** Ed25519 minisign detached signature files (`.minisig`), verified with a
verify-only crate; the payload is a domain-separated ASCII statement over the content digest so
that the signature is independent of transport encoding and names the object:

- Add-on: `gorca-addon-v1\n<plugin-id>\n<PD-1 sha256 hex>\n`
- Weight pack: `gorca-weights-v1\n<pack-id>\n<pack-version>\n<sha256-of-file hex>\n`

A signature over an archive's raw bytes is not used. Verification computes the digest from the
bytes actually used (after extraction/read) and checks the signature over that digest and id.
Invalid signature (bad maths, malformed file, claimed id/digest mismatch) always refuses the
add-on/pack. A valid signature by an unknown key is not invalid: it is reported with the key id
and treated as unsigned (`UnknownKey`) unless the caller requires trusted keys.

**Keys.**

- Two release keys, generated and held by the owner outside the repository and CI:
  `gorca-addons-1` (third-party/first-party reference add-on packages) and `gorca-weights-1`
  (weight packs). Separate keys limit blast radius and allow independent rotation; one key is
  acceptable if the owner prefers (signature names the key id).
- Public keys are committed as constants in the daemon/verifier (so a portable binary verifies
  offline) and installed as `/usr/share/gorca/keys/<keyid>.pub` (root-owned, read-only).
  `gorca keys list` prints ids, fingerprints and roles. A user key directory
  `~/.config/gorca/keys/` with explicit `gorca keys add <file>` (prints fingerprint, requires
  confirmation) is specified for 1.0/local testing; in 0.9 only embedded and root-owned keys are
  trusted automatically, plus `--key FILE` on verify/install for offline owner/test verification.
- **Owner key steps:** generate `minisign -G` on the owner machine (offline media or password
  manager; secret key 0600, never in git or CI), commit only the public key and its fingerprint,
  sign release artifacts locally with `tools/release/sign-artifact.sh`, publish fingerprints in
  release notes and the user guide. CI never signs in 0.9; artifacts requiring signatures are
  published unsigned by CI and signed by the owner before publication (same pattern as apt).
- **Rotation/revocation:** a new gorca release embeds the new public key alongside the old one
  and names the rotation in release notes; signatures may then use the new key; the old key is
  dropped in a later release. There is no online revocation fetch in 0.9. Revocation is local
  (`gorca plugin untrust`, `gorca keys` in a future release) or by new gorca release removing
  the key; compromised keys must be rotated through a new gorca release and apt keyring
  (ADR-0012 §2.6). Revocation of a specific artifact digest is local untrust/remove; a published
  revocation list in a future catalog is deferred.

**Trust levels are unchanged.**

- **T2 first-party** is defined only by compiled `plugins/pins.txt`. A signature never promotes a
  package to T2, never grants reserved ids or the `gorca.` prefix, and never skips pin
  verification; hash mismatch stays a spoken refusal.
- **T3 local** is trusted only by the user's digest record (`plugin-trust.toml`). A valid
  release-key signature is shown as provenance at install/trust time ("signed by gorca release
  key <id>") and recorded in the trust record; it does not auto-trust. Unsigned packages stay
  installable with the existing spoken warning; a new notice states "signature invalid" only
  when a `.minisig` is present and fails (refusal, not demotion).
- **T3-dev** and `--ext-dev` unchanged (session-only trust, T3 rules).
- **Same-user threat model unchanged:** the signature protects against silent replacement by a
  different build or a download substitution when the key is trusted; it does not defend against
  a same-user attacker who can edit the trust file or present a tree (ADR-0031 TR-3).

**Trust-file v2.** `plugin-trust.toml` bumps `version = 2`; the only addition is an optional
per-plugin informational record:

```toml
[[plugin]]
id = "example.helpdesk"
digest = "sha256:5b1f...e0"
manifest = "sha256:9c42...7a"
level = "trusted"
enabled = true
consent = ["act"]
signed-by = "gorca-addons-1"     # optional; informational, never required for validity
```

Version-1 files remain readable (records treated as unsigned); the writer emits version 2
atomically as today. Unknown keys in a record still ignore that record (TR-2). A signature
present at install but not recorded cannot make an untrusted package run; the digest pin
remains the gate.

**Signature status enum (CLI, install, verify, diagnostics):**

```rust
pub enum SignatureStatus {
    Unsigned,
    Valid { key_id: String },        // trusted embedded or root-owned key
    UnknownKey { key_id: String },   // signature parses, key not trusted
    Invalid { reason: SignReason },  // malformed, bad signature, id/digest mismatch -> refuse
    NotChecked,                      // directory install without sidecar; no signature offered
}
```

Diagnostics and logs carry only `SignatureStatus` kind and key id, never file contents or text.

### 2.3 Install, trust and update lifecycle

Extends the ADR-0031 §2.3.3 local state machine with an archive/signature pre-stage:

| Input event | Resulting state | Notes |
|---|---|---|
| `gorca plugin install <dir>` | validate MV/PK/ABI/size → `Found` (untrusted) | unchanged; `NotChecked` unless a sidecar is supplied |
| `gorca plugin install <archive.gorca-addon>` | bounded extract → validate → PD-1 → signature check → atomic swap → `Found` | invalid archive/limits/MV/PK/ABI refuses before commit; invalid signature refuses; `Valid`/`UnknownKey`/`Unsigned` shown in review |
| `gorca plugin trust <id>` | review prints digest, permissions, hosts/apps, signature status; type id (+ `--digest`) → `Trusted` (record v2 with `signed-by` if valid) | trust always pins the digest it displayed; never trusts by signature alone |
| `gorca plugin trust` on `Changed` | prints diff vs previous manifest and "code changed"; new digest → `Trusted` | required for every update, signed or not |
| new archive installed over an existing id | atomic swap → `Changed { trusted }`; old code stopped at switch point, facts retracted, one notice | no silent update; applies to trusted same-key signatures too |
| signature sidecar changed / key revoked by new gorca release | re-check on next trust/verify or startup for system packs; `UnknownKey` does not break an already pinned digest | invalid signature on a new install refuses |

**First-party updates** follow the Debian package/bundle: daemon, extensions and pinned add-ons
are replaced together; the compiled pins and directories match; a running daemon keeps the old
binary until restart and refuses mismatched on-disk add-ons if files changed underneath. No
per-file signing or hot update path for T2.

**Weight packs:** installation/update is replacing a file (package or user copy); verification
runs on load and in `gorca weights verify`. Any change of pack id/version/dimensions/contracts
or invalid checksum/signature falls back to closed-form and records a diagnostic; `explain`
names the pack id/version or "closed-form". Enabling `experimental.learned_weights` remains an
explicit configuration change; installing a packed weight file never auto-enables learning.

**Revocation and rollback:** local untrust/remove is immediate (switch point, fact retraction,
cache purge). There is no remote kill switch in 0.9. A bad pack is rolled back by restoring the
previous file/package or removing it; the loader falls back closed-form. A bad plugin is
untrusted; the previous version is not kept (PK-2: one version per id), so rollback means
reinstalling the previous archive and re-trusting it.

### 2.4 Local catalog, no remote store

- **0.9: no store server, no index fetch, no update check, no telemetry.** The signing keys and
  local trust records are usable entirely offline.
- **Optional local index format `gorca.index.v1`** (TOML) for offline bundles, release assets,
  study USB media and future store reuse:

```toml
version = 1
[[addon]]
id = "example.helpdesk"
version = "1.4.0"
archive = "example.helpdesk-1.4.0.gorca-addon"
archive-sha256 = "<hex>"
digest = "sha256:<PD-1>"
min-gorca = "0.12.0"
world = "site"
author = "Jane Doe"
key-id = "gorca-addons-1"
signature = "example.helpdesk-1.4.0.gorca-addon.minisig"   # optional
```

  The index itself is signed with a release key (`gorca.index.v1.minisig`); CLI support is
  `gorca plugin install --index FILE <id>` and `gorca plugin list --index FILE` (read-only). It
  never resolves network URLs in 0.9; an entry with a `url` field is ignored/refused.
- **Future store (1.0+):** a static HTTPS index signed with the same keys, fetched only on an
  explicit user command (never automatically), with a PSL policy for third-party wildcards
  (ADR-0031 MV-1) and a published revocation list. No payments, accounts or private data. That
  needs its own ADR amendment; 0.9 does not depend on it.
- **Extensions:** first-party `ext-*` components remain part of the gorca package (WIT version
  compatibility checked at load). Third-party extension distribution stays out of scope; third
  parties write WASM plugins governed by this ADR and ADR-0031.

### 2.5 Weight-pack provenance, verification and privacy

- `gorca weights verify` (text and `--json`) always prints the **actual** pack format from the
  header (v1 `gorca.weights.v1` or v2 `gorca.weights.v2`), not a constant (fixes
  `crates/gorca-daemon/src/weights.rs:72,142`), plus pack id/version, operator, encoders,
  contracts, corpus id/sha256, seed, licence, provenance note, byte size, sha256, tensors and
  similarity metadata. No tensor values, no user data.
- Verification additionally reports `signature_status`, `key_id`, and whether a `.minisig`
  sidecar was found beside the pack; `--require-signature` makes unsigned an error (for
  package/system-pack checks and owner scripts). Exit code is non-zero for any failure,
  including `Invalid` or a sidecar whose id/version/digest does not match.
- Shipped first-party packs must be signed with `gorca-weights-1`; the signature binds pack id,
  version and file sha256 to the header provenance fields, making the licence/provenance manifest
  tamper-evident. External Degtyar packs are never redistributed by gorca; the user places the
  file and sees provenance/licence and signature status.
- No pack loading, verification or install touches the network; no user identifiers are written
  into packs or logs; `explain` shows pack id/version only.

### 2.6 Audit, reproducibility and quick fixes

- `tools/build-plugins.sh` / `cargo xtask build-ext` remain deterministic (pinned toolchain,
  `rust-src`, sorted inputs); `.gorca-addon` archives are reproducible (fixed owner/mtime/order,
  pinned zstd version recorded in manifest/build info); PD-1 digest is identical for directory
  and archive.
- `tools/release/sign-artifact.sh` signs add-on archives, index files and weight packs locally
  and verifies its own output; `gorca plugin digest`, `gorca plugin check`, `gorca weights
  verify --json` provide audit evidence; signatures and public keys are recorded in release
  notes; licence/provenance fields and `THIRD-PARTY-LICENSES.html` accompany releases.
- Files expected in the 0.9d slices: `crates/gorca-plugin-host/src/{signature,archive}.rs`
  (new, verify-only + bounded extraction), trust-store v2 migration, `crates/gorca-daemon/src/
  {weights.rs,cli.rs,plugins.rs}`, `crates/gorca-content/src/weights.rs` (format accessor),
  `tools/build-plugins.sh`, `tools/release/sign-artifact.sh`, `plugins/pins.txt` unchanged.

## 3. Alternatives considered

| Option | Why rejected / when it would win |
|---|---|
| OpenPGP (sequoia) for plugins/weights too | Heavy verification dependency and key-management surface for data artifacts; apt already requires OpenPGP (ADR-0012). One OpenPGP key for everything is simpler for the owner but enlarges the parser surface and couples apt key rotation to pack rotation |
| Embed signature in `gorca.weights.v3` / manifest block | Breaks frozen v1/v2 format and offsets; detached signatures keep formats stable and work for archives/directories alike |
| Sign raw archive bytes | Recompression/repacking invalidates verification and ties trust to one encoding; signing PD-1 digest is transport-independent and matches ADR-0031 TR-1 |
| Automatic trust by release-key signature / T2-by-signature | Key compromise would grant first-party privileges and bypass user review; T2 pins must remain the only path to reserved ids/system scopes |
| Remote store/index with fetch and auto-update now | Product invariant "no network by default", no server/operational budget, PSL wildcard and revocation policies unresolved; local catalog format is forward-compatible |
| Require signatures for third-party plugins in 0.9 | Most local authors cannot get into a release-key signing flow; digest pin + explicit trust is the approved local model (ADR-0031). Requiring can be a store policy at 1.0 |
| No signatures at all (status quo) | Leaves release weight packs and shared add-on archives without provenance; owner-local signing is cheap and verify-only code is small |
| Directory-only packages forever | Workable locally, but a single archive is needed for sharing, bundles, catalogs and signatures; directory support remains for development and `--ext-dev` |

## 4. Consequences

- Local plugin sharing gets a deterministic `.gorca-addon` envelope; existing directories,
  digests, pins and trust records keep working.
- Third-party signatures are optional in 0.9; nothing changes in trust tiers or the same-user
  threat model. A future store can require valid signatures without format changes.
- Weight packs get tamper-evident provenance; the format stays v1/v2 and verification remains
  metadata-only and offline.
- Owner signs release artifacts locally before publication (same operational model as apt);
  key loss requires a new key in a new gorca release.
- No remote store, auto-update or online revocation in 0.9; the local index format is the
  migration path.
- The `format` label bug is fixed for both text and JSON, with v1/v2 tests.

## 5. Metrics to validate

| Metric | Target | Evidence |
|---|---|---|
| Signature verification | valid/minisign round-trip; tamper of one byte, id, version or digest fails; unknown key reported as `UnknownKey`; no signature accepted in `--require-signature` mode | unit/integration tests with fixtures and a test-only key |
| Archive extraction | symlink/`..`/absolute/duplicate/oversize/entry-count bombs refused before commit; decompression cap enforced; directory and archive produce identical PD-1 | fuzz/property tests, fixtures |
| Trust-file migration | v1 read (records unsigned), v2 write/read round trip, unknown key ignored per record, atomic rewrite/lock preserved | trust-store tests |
| Weights verify | v1 and v2 print the actual `gorca.weights.v1/v2` format label; JSON includes signature status; exit codes correct; metadata only | daemon weights tests (extend existing `verify_prints_metadata_only`) |
| No network | plugin install/trust/verify, weights verify/load, catalog read perform no socket syscalls | strace/private-session harness |
| Reproducibility | two builds of the same add-on archive byte-identical; PD-1 stable; signature file independent of archive compression | `tools/build-plugins.sh` twice + hash compare |
| Latency | signature check < 1 ms per package; weight-pack verify dominates by sha256 (16 MiB target well under 200 ms) | bench/test measurement, recorded |

## 6. Open questions for owner

1. **Keys:** approve two owner-generated minisign keys (`gorca-addons-1`, `gorca-weights-1`) or
   one; confirm owner-local signing and public-key fingerprint publication (no CI secret in 0.9).
2. **Third-party signatures:** optional with warning (recommended for 0.9) or required for
   `gorca plugin install`? If required, how do local authors get a key (only project release keys
   exist)?
3. **Store timing:** confirm no remote store/index fetch in 0.9 and 1.0 preview; local signed
   index only. When should the 1.0 store amendment (HTTPS static index, PSL wildcard policy,
   revocation list) be designed?
4. **Weights distribution:** confirm no non-qualified weights pack ships in 0.9 and that a
   qualified pack would be an optional signed `gorca-weights` package with `/usr/lib/gorca/weights`
   support; or keep user-file-only distribution until 1.0?
5. **Trust-file version 2** (optional informational `signed-by`) — accept the bump and migration?
6. **Revocation:** is offline/manual revocation (local untrust; key change via new gorca
   release) acceptable until a store exists, or is a root-owned revocation list file needed in
   0.9?

## 7. Evidence index

- `docs/adr/0026-wasm-plugin-model.md` §2.7 (trust tiers, pins, reserved ids, same-user threat
  model, "store and signatures are ADR-0020"); `docs/adr/0031-local-third-party-plugins.md`
  §2.2 (PK-1..PK-5, PD-1, manifest v2), §2.3 (trust record TR-1..TR-3, CLI, state machine),
  §2.11.4 (system scopes package); `docs/adr/0039-layered-contracts-adaptive-experience-and-map.md`
  §6.2 (`gorca.weights.v1` format, limits, `gorca weights verify`, no fetch); ADR-0012
  (apt signing, packages, release pipeline).
- Verified in code: `crates/gorca-daemon/src/weights.rs` (format label lines 68-73, 117-163,
  `DEFAULT_WEIGHTS_FILE`, tests); `crates/gorca-content/src/weights.rs` (`WEIGHTS_MAGIC`,
  `WEIGHTS_VERSION`/`_V2`, `MAX_PACK_BYTES`, header validation, `PackSummary`); `crates/
  gorca-daemon/src/cli.rs` (weights command, user data dirs); `crates/gorca-plugin-host/src/
  trust_store.rs` and `local.rs`; `plugins/pins.txt`, `plugins/{system-scopes,telegram-web}/`;
  `tools/build-plugins.sh`; `tools/install-dev.sh`; ADR-0031 §2.6 (authoring CLI).
- `docs/status.md` (plugins experimental/off, store/signing Phase 4, 0.8.1 weights candidate
  local-only and non-qualified); `docs/guide/writing-a-plugin.md`; `docs/user-guide/
  adaptive-layers.md`.
- No implementation code written; no command run against the live session; no key material
  created; nothing committed.
## 8. As-built notes (0.9.0 release candidate, accepted 2026-12-24)

Status: **Accepted r2 as the design of record for plugin/extension/weight-pack packaging,
signing and the local catalog.** Only part of it is implemented in the 0.9.0 release candidate,
and the owner decision of 2026-12-24 moved the 0.9d4 security/licence audit (which would cover
the signature/key threat model and notices) to the backlog. No signed add-on, signed weights
pack or local catalog is claimed to exist in the 0.9.0 RC.

- **Implemented in 0.9.0 RC:**
  - `gorca weights verify [PATH] [--json]` prints the actual pack format from the header
    (`gorca.weights.v1` or `gorca.weights.v2`) instead of the constant `WEIGHTS_VERSION`, with v1
    and v2 tests; it prints metadata only and never tensor values
    (`crates/gorca-daemon/src/weights.rs`, `crates/gorca-content/src/weights.rs`).
  - Advisory plugin-hints runtime (0.9d0 QF-2): typed `PluginHints` keyed by `SrcNodeId`, with
    provenance/confidence/hedging, retraction on token drop or mask/scope close, elements
    chooser detail annotation and `info.suggestions` candidate annotation; hints never override
    observed labels/order and never add or auto-enable behaviour.
  - T2 compiled pins, T3 digest/trust (`version = 1`), first-party plugin packages and the
    no-network product invariant are unchanged from ADR-0026/ADR-0031 and ship in 0.9.0.
- **Not implemented in 0.9.0 (backlog/future release, as designed in §2):** `.gorca-addon`
  tar.zst envelope, detached minisign/Ed25519 signatures over PD-1 digests and weight-pack
  SHA-256, `gorca-addons-1`/`gorca-weights-1` public keys and the owner key ceremony, trust-file
  `version = 2` informational `signed-by`, signed local `gorca.index.v1` catalog,
  `/usr/lib/gorca/weights` system path, and update/revocation lifecycle commands. Until they
  land, installing a plugin is the existing manual `gorca plugin install`/`trust` flow and a
  weights pack is a manually placed user file verified at startup; no pack is bundled in 0.9.0.
- **Weights format as built:** `gorca.weights.v1` and `gorca.weights.v2` (format 2,
  `learned.v2`/`similarity.v4`, 27-tensor candidate) are accepted; the 0.9c v2 attention tensors
  are identity `W` and zero `a` (uniform neighbour attention) and attention training is deferred.
  The 0.8.1 real-corpus candidate remains local/opt-in, and no qualified pack is shipped in
  0.9.0 (ADR-0012 §8, `docs/plan/checklists/0.9.0.md`).
- **Owner decisions still open:** key generation/custody and fingerprints, whether third-party
  signatures are optional or required, weights-pack distribution and the local catalog timing
  remain open questions from §6; pending owner answers, nothing in 0.9.0 changes the trust
  behaviour of ADR-0026/ADR-0031.
