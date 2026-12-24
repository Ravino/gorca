# CI/CD optimization and CI fixes (0.9.1)

Status: 2026-12-24, implemented for `v0.9.1`. The published `v0.9.0` tag, GitHub Release and
assets remain immutable. This note records the pre-change timings from public Actions runs,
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

## Expected effect and runner minutes

The following are design estimates from the measured step baselines, to be replaced with
measured `v0.9.1` run results in the release record. First-run cold-cache jobs dominate:
`clippy` and `build` no longer serialize behind one another, and the four test shards run in
parallel after `build`; on tags `bundle` overlaps the Debian chain and all checks.

| Scenario | Before | Expected after |
|---|---|---|
| Main/PR wall clock | ~35m (`Check`) | ~12–18m (cold `build` ~9–12m + tests ~5–7m; parallel `lint`/`clippy`/matrix); warm target cache should be lower |
| Tag wall clock | ~47m (`Check` 35m + bundle 12m) | ~18–22m (max of check ~16–20m, Debian chain ~18–20m, bundle ~13–15m + release ~1m) |
| Tag runner-minutes | ~52m (`Check` 35m + matrix 5m + bundle 12m) | ~80–105m (split jobs duplicate setup and restore caches; 8 test shards add overhead) |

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

- YAML parsed for both workflows and the composite action; `bash -n` on changed release
  scripts; GitLab shard package lists cover every workspace member exactly once.
- Targeted tests run locally with and without `GORCA_CI_SKIP_SLOW=1`: model p99 test passes
  strict locally and prints the visible `SKIP:` line in CI mode; all six functional worker
  tests pass under CI-scaled waits; epoch helper returns the changelog date when git is absent
  and `0` for an empty tree, never empty.
- The post-change wall-clock and runner-minute numbers are measured from the `v0.9.1` main and
  tag runs and reported in `docs/reports/2026-12-24-release-engineer-publish-v0.9.1.md`; update
  the estimate table with those values when the run completes.
