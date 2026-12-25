# CI/CD optimization and CI fixes (0.9.1, updated for 0.10.0)

Status: 2026-12-25, implemented for `v0.9.1`; the 0.9.2 source-job fix, the 0.9.3
tag-fix/timing results and the 0.10.0 release are recorded below. The published `v0.9.0`–`v0.9.2` tags, GitHub Releases
and assets remain immutable. This note records the pre-change timings from public Actions runs,
the post-change job graph, the gates preserved, and the runner-minute trade-off. GitHub Actions
figures are wall-clock durations from the public repository (`Ravino/gorca`, visibility
`PUBLIC`, verified 2026-12-24 with `gh repo view`); runners are 4-vCPU `ubuntu-latest` x86_64
Linux hosted runners.

## Why 0.9.0 CI was red

Two independent failures were observed on the published `v0.9.0` runs:

- Tag run `51620256244`: `Debian source package` failed after 33 s because the Debian container
  checkout was owned by another uid. Git reported `dubious ownership`, the tag creator-date
  lookup returned empty, and `build-source-package.sh` rejected the empty
  `SOURCE_DATE_EPOCH`. `Check` failed after 29m09s in the second (all-CPU-disabled) pass at
  `gorca-exp --test model predict_latency_stays_within_budget_in_debug` (`model.rs:783`,
  debug p99 > 100 µs on the shared runner). Downstream `debian-binary`, `lintian`, `apt-repo`
  and `release` jobs were skipped.
- Main run `51620253058` attempt 1/2: `Check` failed at
  `crates/gorca-core/src/experience/worker.rs:2110` on
  `model_worker_trains_saves_v2_reloads_and_resets` with
  `assertion failed: rt.flush(Duration::from_secs(5)).await` (attempt 1 at 16m02s, attempt 2 at
  15m56s). Locally the test passes in ~1.5 s; the 5 s functional wait was not enough under
  shared-runner contention.

## Why the v0.9.1 tag CI was red

The `v0.9.1` main run `51641068025` was green. Its tag run `51644330556`
(2026-12-24 18:31:04–18:46:21Z) had 17 passing jobs — lint, clippy, build, all eight test shards,
all five CPU profiles and the portable bundle (700s) — and one failure: `Debian source package`
failed after 41 s, so `debian-binary`, `lintian`, `apt-repo` and `release` were skipped. The
vendoring step exported legacy `CARGO_NET_OFFLINE=0`; Cargo 1.99 accepts only `true`/`false` and
failed with ``error in environment variable `CARGO_NET_OFFLINE`: provided string was not
`true` or `false` ``. A warm local Cargo cache hid this locally; the fresh `debian:trixie`
container exposed it. **0.9.2 fix:** `tools/release/build-source-package.sh` defaults `GORCA_VENDOR_OFFLINE` to
`false`, accepts legacy `1`/`0` and true/false case-insensitively, normalizes to Cargo
`true`/`false`, and rejects any other value before vendoring; `debian/rules` and
`debian/build-payload.sh` default `CARGO_NET_OFFLINE` to `true`. Validated in a fresh
`debian:trixie` container with Cargo 1.99.1 and empty `CARGO_HOME` (see
[`0.9.2-rc-notes.md`](0.9.2-rc-notes.md)).

## Why the v0.9.2 tag CI was red

The `v0.9.2` tag run `51648633895` (18:59:42–19:29:17Z, 29m35s wall, 102.6 active runner-min,
24 jobs: 19 passed, 2 failed, 3 skipped) proved the source fix in real CI (`Debian source
package` 143s), and also passed the portable bundle (480s), the first full `Debian binary
packages (two clean builds)` run (1552s), `Lintian` (48s), lint/clippy/build, the CPU matrix
and seven of eight test shards. Two jobs failed:

- `Tests (testkit)` failed after 322s in
  `metrics_counters_explain_labels_and_local_query_latency` at
  `crates/gorca-testkit/tests/accesskit_acceptance.rs:1080` ("the core fused the AccessKit
  node"): the known async race after `wait_texts(1)`. Fixed by `59ecc8d7` on main, which waits
  up to 5s for `find_node(app, "Submit")` with `snap.sem().entry.is_some()`.
- `Static apt repository staging` failed after 30s with
  `tools/release/deb-common.sh: Syntax error: "(" unexpected (expecting "}")`: GitHub
  container jobs (`debian:trixie`) default `run` to `sh -e {0}` (dash), while the step sources
  bash `deb-common.sh` (bash arrays for optional owner-key signing). Fixed by `2e60b0bc` on
  main, adding `shell: bash` to that step only; the exact step passed under bash in a fresh
  `debian:trixie` container with the v0.9.2 assets.

`Tagged release publication` was skipped; the v0.9.2 release was published manually and
verified. The follow-up main run `51653580307` at `2e60b0bc` passed the AccessKit `testkit`
shard but exposed a third timing-sensitive test: `Tests (rest)` failed in
`gorca-fact-api::runtime::order_independence_of_admission_and_register_state`
(`crates/gorca-fact-api/tests/runtime.rs:1200`) because the test offered four facts and called
`pump` once under the hard 50 us wall-clock cap; on a loaded runner one delivery admitted only
Name facts while another admitted Name + Description. Fixed by `ac9166a9` on main, draining
`pump` while `report.more` before comparing snapshots. Main run `51656080590` at `ac9166a9` is
green (19:50:00–20:06:02Z, 16m02s wall, 62.2 active runner-min, 16/16 active jobs).

## Before: measured baseline

| Run | Job | Duration | Notes |
|---|---|---|---|
| `51542390227` (`v0.8.1` tag) | `Check (fmt, clippy, rules, tests)` | 35m12s | fmt + clippy + xtask rules + audit + full workspace tests normal, then full workspace tests with `GORCA_CPU_DISABLE=all` sequentially |
| `51542390227` | `Tagged release bundle` | 11m49s | started after Check passed; built and packaged the bundle, downloaded Debian artifacts, published the Release |
| `51542390227` | CPU matrix (5 profiles) | 54s–1m17s each | five parallel jobs, ~5 runner-minutes |
| `51542386643` / `51542390227` main | `Check` | 34m37s / 35m12s | same sequential job on main |
| `51620256244` (`v0.9.0` tag) | `Check` | 29m09s (failed) | first pass completed; second all-CPU-disabled pass failed in the p99 test |
| `51620256244` | `Debian source package` | 0m33s (failed) | `dubious ownership` → empty epoch |
| `51620256244` | CPU matrix (5 profiles) | 1m08s–1m26s each | 5 / 5 passed |
| `51620253058` main attempt 1/2 | `Check` | 16m02s / 15m56s (failed) | failed in the worker 5 s flush; attempt 2 used the warm target cache |
| `51620253058` | CPU matrix (5 profiles) | 1m12s–1m28s each | 5 / 5 passed |

`v0.8.1` tag end-to-end from Check start to Release finish was about 47 minutes (Check 35m12s
+ bundle 11m49s; the matrix overlapped Check). The old workflow had no per-job timeout and
re-ran `apt-get update`/toolchain setup at the start of every tag job.

## After: 0.9.1 workflow

### GitHub Actions (`.github/workflows/ci.yml`, `.github/actions/setup/action.yml`)

- **Composite setup** (`.github/actions/setup/action.yml`): one reusable setup for system
  packages, Rust `1.99.1` with `rustfmt`/`clippy`/`rust-src` and the wasm/musl targets, Cargo
  registry/git cache (`cargo-registry-<lock-hash>`), and an optional cached Debian 13
  liblouis 3.33.0 prefix (fetched with checked SHA-256 only on cache miss).
- **Parallel checks:**
  - `lint` — `cargo fmt --all --check`, `xtask deps`, `strings`, `legacy`, and the read-only
    tree hygiene audit (`pre-publish-audit.sh --quiet --no-history --no-gates`), timeout 20m.
  - `clippy` — `cargo clippy --workspace --all-targets --locked -- -D warnings`, timeout 30m.
  - `build` — compiles `cargo test --workspace --locked --no-run` once and saves the test
    target cache (`save-always: true`), timeout 45m.
  - `tests` — matrix `shard: [core, daemon, testkit, rest]` × `disable: ["", "all"]` =
    8 parallel jobs, all needing `build`, timeout 45m. The shards partition every workspace
    package exactly once; each runs `cargo test --locked <packages>`, then
    `git diff --exit-code -- plugins/pins.txt`. The `daemon` and `rest` shards run
    `tools/build-plugins.sh` once before the tests: their tests invoke it for one package
    (`telegram-web`), and seeding the complete set first keeps a partial rebuild from
    rewriting `plugins/pins.txt` without the other plugin. `GORCA_CI_SKIP_SLOW=1` is set
    globally.
    The old sequential full-workspace normal and all-CPU-disabled passes are replaced by
    this matrix (same coverage, half the critical path).
  - `cpu-matrix` — unchanged 5-profile `gorca-cpu` matrix (`native`, `all`, `avx2`,
    `avx2,fma`, `avx2,fma,sse4.1`), now using the composite setup and `cargo-cpu-v2` target
    cache; manual SDE/qemu jobs stay manual-only.
- **Tag-only packaging/release jobs** (all `if: startsWith(github.ref, 'refs/tags/v')`):
  - `bundle` — portable static-musl/UPX bundle build and packaging (`build-bundle.sh`),
    timeout 90m, parallel with Debian packaging; uploads the tarball, `.sha256` and
    `bundle.env` as `gorca-bundle-<tag>`.
  - `debian-source` — source package, timeout 60m. Added an explicit
    `git config --global --add safe.directory "$GITHUB_WORKSPACE"` step; the packaging scripts
    also pass `git -c safe.directory=...` and use the robust epoch helper.
  - `debian-binary` — two clean `.deb` builds + `verify-debs.sh` from the source artifact,
    timeout 180m, needs `debian-source`.
  - `lintian` — lintian `--fail-on error --show-overrides` (job id/display name clarified
    from the old duplicate `lint`/Lintian naming), timeout 30m.
  - `apt-repo` — unsigned staging or owner-key signing if secrets exist, timeout 30m; uses
    `tools/release/deb-common.sh` `deb_resolve_epoch` (tag date → commit date → changelog date →
    `0`, never empty).
  - `release` — downloads the bundle and Debian artifacts, uploads the combined
    `gorca-<tag>-linux-x86_64` artifact, and creates the GitHub Release only if all checks
    (`lint`, `clippy`, `build`, `tests`, `cpu-matrix`, `bundle`, `debian-source`,
    `debian-binary`, `lintian`, `apt-repo`) passed; timeout 30m. It keeps an existing manually
    published Release's assets untouched.
- **Concurrency, paths, timeouts:** branches and PRs cancel superseded runs
  (`cancel-in-progress: ${{ !startsWith(github.ref, 'refs/tags/v') }}`); tags never cancel or
  lose jobs. `push`/`pull_request` ignore docs-only changes (`docs/**`, `README*.md`,
  `CHANGELOG.md`, `CONTRIBUTING.md`, `THIRD-PARTY.md`, `LICENSE*`); GitHub does not apply path
  filters to tag pushes, so tags always run the full pipeline. Every job has an explicit
  timeout. CI `dev`/`test` profiles disable debuginfo (`CARGO_PROFILE_DEV_DEBUG=0`,
  `CARGO_PROFILE_TEST_DEBUG=0`), shrinking target caches and compile/link time.
- **Test-suite timing fixes:** `predict_latency_stays_within_budget_in_debug` prints a visible
  `SKIP: slow CI runner cannot run timing-sensitive test ...` line when
  `GORCA_CI_SKIP_SLOW=1` (local strict run unchanged); the six new functional worker tests
  use `wait_ci` (6× deadlines only under `GORCA_CI_SKIP_SLOW=1`), while cancellation and
  intentional-timeout tests keep strict deadlines. The visible skip and CI-only relaxation
  follow the existing 0.4/0.8 convention.

### GitLab CI (`.gitlab-ci.yml`)

- `test` split into `test:core`, `test:daemon`, `test:testkit`, `test:rest` (same package
  partition and `plugins/pins.txt` drift check); `build` needs all four.
- `workflow:auto_cancel: on_new_commit: interruptible` cancels superseded branch/MR pipelines;
  tag release pipelines remain non-interruptible.
- `before_script` trusts `$CI_PROJECT_DIR` for git and sources `ci-env.sh`; cache key bumped
  to `cargo-v2`; debuginfo off for dev/test; `GORCA_CI_SKIP_SLOW=1` set.
- `debian:packages` uses `tools/release/deb-common.sh`'s robust epoch helper instead of
  inline `git for-each-ref` fallback. All existing stages, manual tag jobs, artifacts and
  hygiene gate are retained; no new secrets or automatic pushes.

## Measured effect and runner minutes (0.9.1)

Measured from the public `v0.9.1` runs on 2026-12-24 (active job durations from the Actions API):

| Scenario | Before (0.8.1) | 0.9.1 measured | Notes |
|---|---|---|---|
| Main/PR wall clock | ~35m (`Check`) | **15m39s** (18:10:12–18:25:51Z) | 61.4 active runner-min, 16 active jobs; `lint` 48s, `clippy` 81s, `build` 217s, CPU profiles 65–82s; longest `Tests (rest)` 696s, `Tests (rest, CPU disabled)` 563s |
| Tag wall clock | ~47m (`Check` + bundle) | **15m17s** (18:31:04–18:46:21Z) | 75.8 active runner-min; 17 jobs passed, `Debian source package` failed at 41s; bundle 700s; `Tests (rest)` 637s, `Tests (rest, CPU disabled)` 664s; Debian chain skipped after source failure |
| Tag runner-minutes | ~52m | **75.8m** with Debian chain skipped | A full green tag adds `debian-binary`, `lintian`, `apt-repo` and `release`; design estimate was ~80–105m total |
| Tag wall clock (`v0.9.2`) | — | **29m35s** (18:59:42–19:29:17Z) | 102.6 active runner-min, 24 jobs: 19 passed; source 143s, bundle 480s, Debian binary 1552s, lintian 48s; testkit 322s and apt staging 30s failed; release skipped |
| Main wall clock (`v0.9.3` fix) | — | **16m02s** (`ac9166a9`, 19:50:00–20:06:02Z) | 62.2 active runner-min, 16/16 active jobs passed; lint 61s, clippy 98s, build 263s, testkit 291s, rest 530s, rest CPU-disabled 686s |

The pre-change design estimates were ~12–18m main wall clock, ~18–22m tag wall clock and
~80–105m tag runner-minutes. The 0.9.1 main run confirms the wall-clock estimate; the tag run
was 15m17s only because the Debian chain stopped at `debian-source` after 41s. The `v0.9.2` tag
run settled the full tag cost: 29m35s wall and 102.6 runner-min with `debian-binary` 1552s,
`lintian` 48s and `bundle` 480s; it was not green because of the testkit and apt-shell failures.
The `v0.9.3` tag run is expected to complete `apt-repo` and `release` with both fixed.

**Public repository vs private quota:** `Ravino/gorca` is public, where standard GitHub-hosted
runner minutes are free (billing only applies to private repositories; public repositories
also have a 20-concurrent-job limit on the standard plan; the tag graph peaks at 18 concurrent
jobs: build + 5 CPU matrix + bundle + source + 8 tests + later lintian/apt overlap, below the
cap). Wall-clock time and queue time are therefore the binding cost here; the split reduces
wall clock at the price of higher summed runner-minutes. If the repository were private, the
same matrix would consume roughly double the included minutes, and a private deployment
should drop the duplicated test matrix (for example run the all-CPU-disabled mode only on
`main`/tags or combine two shards) or use self-hosted runners.

## Validation and follow-ups

- 0.9.1: YAML parsed for both workflows and the composite action; `bash -n` on changed release
  scripts; GitLab shard package lists cover every workspace member exactly once. Targeted tests
  run locally with and without `GORCA_CI_SKIP_SLOW=1`: model p99 test passes strict locally and
  prints the visible `SKIP:` line in CI mode; all six functional worker tests pass under
  CI-scaled waits; epoch helper returns the changelog date when git is absent and `0` for an
  empty tree, never empty.
- 0.9.2: in a fresh `debian:trixie` container with Cargo 1.99.1 and empty `CARGO_HOME`, direct
  `CARGO_NET_OFFLINE=0` reproduces the Cargo env error; invalid `GORCA_VENDOR_OFFLINE` fails
  closed before vendoring; default `false` vendors online; legacy `0` maps to online; legacy
  `1` and `true` vendor offline from a warm cache; offline `true` on an empty cache fails
  closed; `dpkg-source -x` plus `cargo metadata --offline --locked` succeeds.
- 0.9.3: fixes above are on public main `ac9166a9`; tests verified locally (AccessKit targeted
  test, full `gorca-fact-api` runtime test file 26/26 and 50 repeats, apt staging step under
  bash in fresh `debian:trixie` container). Main run `51656080590` at `ac9166a9` is green.
- 0.9.3 tag run `51658844809` completed green (40m23s wall, 119.9 runner-min; source 145s, bundle 576s, Debian binary 2139s, lintian 60s, apt staging 39s, release 36s).
- 0.10.0: no CI job-graph or workflow changes; main run `51755073778` and tag run
  `51755074294` both failed only `Tests (core)` normal + CPU-disabled at the new X-6
  privacy-epoch test (`fuse_tests.rs:629`: expected epoch 2, got 3; the 200 µs `STEP_BUDGET` can
  publish the marked subtree over two steps and bump the epoch twice). Tag CI otherwise passed
  source 127s, bundle 556s, Debian binary 1389s, lintian 58s, apt staging 41s; release job was
  skipped and the release was published manually with locally verified assets. The failed main
  core jobs were rerun and failed again.
- 0.10.1: test-only fix makes the X-6 assertion require notification and epoch advancement
  (`epoch_after > epoch_before`) instead of an exact increment; no workflow/job-graph changes. Full local
  workspace and both main/tag CI (including the tag release job) verified green on 0.10.1.
