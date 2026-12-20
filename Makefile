# gorca developer entry points. Plain make, no extra tools. The project-local toolchain is
# activated by sourcing env.sh in every recipe (see CLAUDE.md: never use a global toolchain).
SHELL := /bin/bash
ENV   := . ./env.sh &&

.PHONY: install-sounds check ext plugins fmt fmt-check clippy test deps build release portable bench run clean

# The default cue sound theme (ADR-0033): `make install-sounds` for /usr/share (packagers set
# DESTDIR/PREFIX); developers get a symlink from tools/install-dev.sh instead, no root needed.
PREFIX ?= /usr
install-sounds:
	install -d $(DESTDIR)$(PREFIX)/share/gorca/sounds/default
	install -m 0644 packaging/sounds/default/*.wav $(DESTDIR)$(PREFIX)/share/gorca/sounds/default/

# The gates from CLAUDE.md, plus the ADR-0001 dependency rules. All must pass.
check: fmt-check clippy ext test deps

# The shipped extensions as wasm32-wasip2 components, laid out beside the debug and release
# binaries (`target/<profile>/extensions`), where the daemon finds them by default.
ext:
	$(ENV) cargo xtask build-ext

# First-party plugin packages as wasm32-wasip2 components in plugins/dist/<id>/ plus the pin
# list plugins/pins.txt compiled into the daemon; run before the daemon build so a pin change
# is part of the same binary (the installer verifies package digests against the compiled pin).
plugins:
	$(ENV) tools/build-plugins.sh

fmt:
	$(ENV) cargo fmt --all

fmt-check:
	$(ENV) cargo fmt --all --check

clippy:
	$(ENV) cargo clippy --workspace --all-targets -- -D warnings

test:
	$(ENV) cargo test --workspace

deps:
	./tools/check-deps.sh

build:
	$(ENV) cargo build --workspace

release: plugins ext
	$(ENV) cargo build --release -p gorca-daemon

# Portable static musl release daemon, UPX-packed by default (tools/release/build-portable.sh):
# writes target/portable/gorca and target/portable/gorca.portable.env. Needs the Rust
# x86_64-unknown-linux-musl target, musl-tools, meson, ninja-build, bison, curl-or-wget and
# upx-ucl; libxkbcommon 1.7.0 is built statically from pinned source (see docs/release/portable.md).
portable: plugins
	$(ENV) tools/release/build-portable.sh

bench:
	$(ENV) cargo bench -p gorca-bench

run:
	$(ENV) cargo run -p gorca-daemon

clean:
	$(ENV) cargo clean
