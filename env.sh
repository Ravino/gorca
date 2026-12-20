# Source this file: `. ./env.sh` — activates project-local toolchains.
# The project-local `.toolchain/` is the normal developer setup. A CI runner (or a
# fresh machine) may have its own rustup/cargo/Go on PATH instead; in that case keep
# the ambient RUSTUP_HOME/CARGO_HOME/PATH rather than pointing at directories that do
# not exist (see tools/release/ci-env.sh and docs/release/gitlab-ci.md).
A11Y_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if [ -d "$A11Y_ROOT/.toolchain/go" ]; then
    export GOROOT="$A11Y_ROOT/.toolchain/go"
    export GOPATH="$A11Y_ROOT/.toolchain/gopath"
    export GOMODCACHE="$GOPATH/pkg/mod"
    export GOTOOLCHAIN=local
    PATH="$GOROOT/bin:$GOPATH/bin:$PATH"
fi
if [ -d "$A11Y_ROOT/.toolchain/rustup" ]; then
    export RUSTUP_HOME="$A11Y_ROOT/.toolchain/rustup"
fi
if [ -d "$A11Y_ROOT/.toolchain/cargo" ]; then
    export CARGO_HOME="$A11Y_ROOT/.toolchain/cargo"
fi
if [ -d "$A11Y_ROOT/.toolchain/cargo/bin" ]; then
    PATH="$A11Y_ROOT/.toolchain/cargo/bin:$PATH"
fi
export PATH
# Use the whole 16-thread / 30 GB host for builds and tests, but at low CPU and
# I/O priority so the owner's live desktop and screen reader always win.
# Builds share one cargo lock, so parallel agents queue rather than multiply.
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-14}"
export RUST_TEST_THREADS="${RUST_TEST_THREADS:-14}"
renice -n 10 -p $$ >/dev/null 2>&1 || true
ionice -c 2 -n 7 -p $$ >/dev/null 2>&1 || true
if [ -d "$A11Y_ROOT/.toolchain/venv" ]; then
    export VIRTUAL_ENV="$A11Y_ROOT/.toolchain/venv"
    export PATH="$VIRTUAL_ENV/bin:$PATH"
fi
