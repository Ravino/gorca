# Writing a gorca plugin

This guide is for an author writing a plugin for gorca. A plugin is a WebAssembly component
that gets its application knowledge into gorca's model as **facts**: names, roles, levels,
states and structure. The core does the speech, the key handling and the trust decisions; the
plugin never speaks, never reads the keyboard and never touches the network or the filesystem.

Everything here works with a gorca binary and a Rust toolchain with the `wasm32-wasip2` target
(`rustup target add wasm32-wasip2`); you do not need gorca's source tree.

## 1. Scaffold, build, trust

```sh
gorca plugin new example.helpdesk --site 'https://helpdesk.example.org/*'
cd example.helpdesk
gorca plugin build --install --trust
```

* `gorca plugin new ID --site URL_PATTERN` creates a `site` plugin that matches pages of one
  exact host. `--app SELECTOR` creates an `app-module` plugin that matches an application
  (see §2). The project is a standalone Cargo workspace with the SDK files inside it.
* `gorca plugin build` compiles `src/` for `wasm32-wasip2` (`cargo build --release --target
  wasm32-wasip2`), assembles `dist/<id>/` in the package layout (manifest, component, catalogs,
  licenses) and runs the same check as `gorca plugin check` — manifest rules, package layout and
  the computed compatibility of the component with this gorca.
* `--install` copies the package into `$XDG_DATA_HOME/gorca/plugins/<id>/`. `--trust` then
  shows the review and asks you to type the plugin id; it writes
  `$XDG_CONFIG_HOME/gorca/plugin-trust.toml` with the exact package digest it displayed.
  Installing never trusts, and trusting never happens inside the daemon.

The SDK is also available on its own:

```sh
gorca plugin sdk --out ./sdk
```

It writes the WIT package the binary implements (`wit/gorca-ext-0.12/`), `src/codes.rs` with
the registry constants, `manifest.schema.json`, the MIT and Apache licenses and a short
`SDK.md`. The SDK is MIT OR Apache-2.0; a private plugin carries no GPL obligation from the
interface.

## 2. Manifest

`manifest.toml` is the whole declaration of what the plugin is and may do:

```toml
manifest-version = 3

[plugin]
id = "example.helpdesk"
name = "Helpdesk"
version = "1.4.0"
author = "Jane Doe"
world = "site"            # "site" | "app-module"
class = "interactive"     # optional prior; "refinement" never gates a turn
min-gorca = "0.12.0"      # behaviour floor only; compatibility is computed

[permissions]
grants = ["read-names", "read-attributes", "contribute-facts"]

[permissions.reasons]     # one key of the plugin's own i18n/en.msg per grant
read-names = "reason-read-names"
read-attributes = "reason-read-attributes"
contribute-facts = "reason-facts"

[match]
urls = ["https://helpdesk.example.org/*"]

[[watch]]
id = 1
class = "ticket-row"
```

* **Identity** (`id`, `name`, `author`) is ASCII only: `id` is `[a-z0-9-]+(\.[a-z0-9-]+)+`,
  at most 64 bytes, and may not start with `gorca.` or `dev.`; `name` and `author` use ASCII
  letters, digits, spaces and `. - _ ' ( ) &`. A name that sounds like "gorca" or a reserved
  system word is refused. These strings are what gorca speaks as attribution, so they are
  never taken from a catalog.
* **Worlds.** `site` requires a non-empty `[match] urls`; every third-party URL pattern names
  an **exact host** (no `*.` wildcard) and scheme `http` or `https`; `http` is allowed for
  intranet pages and flagged in the trust review. `app-module` requires a non-empty
  `[match] apps`: a bare executable name (`gedit`), `exe:<canonical path>`, `snap:<name>`,
  `flatpak:<app id>` or `desktop:<desktop id>`. Identities are verified by the host from the
  bus peer; an application's self-reported name is never used to match.
* **Watch selectors** (`[[watch]]`) prefilter nodes in the observed tree: `tag`, `class`,
  `aria-role`, and for applications `role` and `accessible-id`. At least one condition is
  required; the plugin's `derive` is called only for matching nodes.
* **Permissions** are default-deny. Every grant needs a reason key that resolves in
  `i18n/en.msg`; the review shows each grant with its reason. For third-party plugins
  `memory-mib` is capped at 16, `pointer` is never available and `act` needs the user's
  separate consent. `web-events` (manifest version 4) is first-party T2 only and is required
  for an `activate` step or `activate` effect, including bridge dispatch. Manifest version 4
  adds `activate` steps, verification kinds and `show = checkbox`; older v2/v3 manifests still
  parse. The manifest schema is closed: an unknown key is refused.
* **Input policies are document-scope only.** `[[input]]`, `[[pass-keys]]` and the
  `input-policy` grant attach key rules to nodes of a `site` plugin's document scope
  (ADR-0032). An `app-module` manifest that declares them still loads, but the declarations are
  inert: no application row carries a policy and there is no add-on-keys toggle for an
  application scope.

The manifest is pinned with the component and the catalogs in one package digest
(`gorca plugin digest DIR`), so changing a host, an app, a permission, the code or a spoken
string changes the digest and requires a re-trust (the review shows a diff).

## 3. The guest

`src/lib.rs` generates the bindings from the bundled WIT and implements the world's exports:

* `rules`: `attach`, `derive` and `removed`. `derive` receives up to 64 dirty nodes (with the
  matching `[[watch]]` id and cause) and asserts or retracts facts. It reads the **observed**
  rows only (`model::name`, `model::text`, `model::attr`, ...): a plugin never sees another
  plugin's facts. Its result must be a function of those rows and its static manifest data.
  Application rows are native content: their text lives in `model::name` (and attributes such as
  `accessible-id` in `model::attr`), and `model::text` / row text is empty there. Document rows
  carry `model::text` as well. A text-only change on a row never triggers a third-party derive
  (AP-2), so an application plugin is re-derived when a row's name, role or attributes change.
* `commands` and `reactor`: reader-lane commands and replies/timers.
* `warmup`: required; leave `warm` empty unless you want to warm caches. It carries no data,
  and every import behaves as if there were no permission.
* `site-hooks` (site world only): `route-changed` resets state on SPA navigation.

`src/codes.rs` (generated from `gorca-ext-api/codes.snapshot`) gives the registry numbers:

```rust
use super::codes::{GROUP_NAME, ROLE_HEADING};

facts::assert(
    facts::FactTarget::Node(d.node),
    GROUP_NAME,
    &types::PropValue::Text("Report".into()),
    facts::Layer::Patch,
    900,
    None,
);
```

Facts come in two layers: `patch` (S1) and `inferred` (S4, hedged). A user-trusted third-party
plugin's S1 values are tainted: the host tracks them and speech hedges where appropriate.
Message facts reference a key of the plugin's `i18n/<lang>.msg` catalogs
(`[root] id = text`); the catalogs are pinned in the package digest and shown in review.

## 4. Scope, privacy and failures

* The **host enforces the scope.** A site plugin receives rows only from documents whose
  top-level origin matches its manifest, and only for the document generation it matched.
  Nested frames are opaque to third parties. An application plugin sees only the application
  process it matched; embedded web documents (`DocumentWeb` / `Iframe` subtrees) are opaque;
  system scopes (the desktop Shell, authentication prompters, consent dialogs, gorca itself) and
  any scope containing a terminal node are never available to a third party.
* **No unsolicited speech.** A plugin contributes facts; it does not choose words for the
  user. `diagnostics` logs and the host logs never contain page URLs, hosts, node text or
  fact values for third-party plugins.
* **Failures are isolated.** A trap, an overrun or a malformed effect drops the instance,
  keeps the plugin's other scopes running, and counts a strike; repeated faults disable the
  plugin in that scope and eventually quarantine it. A plugin can never stop gorca.

## 5. Development loop

* `gorca plugin build --install --trust` is the loop: it exercises the real package layout,
  digest and trust review. To keep your real trust record untouched while iterating, point the
  XDG directories at temporary ones:
  `XDG_DATA_HOME=$(mktemp -d) XDG_CONFIG_HOME=$(mktemp -d) gorca plugin build --install --trust`.
* `gorca plugin check DIR` validates the package and reports the component's imported ABI
  against the running binary. Before 1.0 there is no compatibility path between minor
  versions: a plugin built against an older `gorca:ext` is incompatible until rebuilt, which
  changes its digest and needs a re-trust. The trust review shows the diff (hosts, apps,
  permissions or "code changed").
* `gorca plugin list` shows each package's state (`found`, `trusted`, `active`, `disabled`,
  `changed`, `incompatible`, `quarantined`). `gorca plugin info ID` shows the full review and
  the digest. `gorca plugin enable|disable|untrust|remove ID` manage a trusted package.

## 6. Shipping

A `dist/<id>/` directory is the complete package:

```text
<id>/
  manifest.toml
  plugin.wasm
  i18n/<lang>.msg     en and/or ru
  LICENSE*, README*   optional, pinned
```

`gorca plugin install <dir>` validates and copies it atomically into
`$XDG_DATA_HOME/gorca/plugins/<id>/`; a user then reviews and trusts it. There is no store or
signature yet (Phase 4); a local package is trusted by the user's own digest record.

Choose an id that does not reveal a private site. Keep spoken catalogs in `i18n/` (English and
Russian are supported), keep the identity fields ASCII, and rebuild after each `gorca:ext`
version bump.
