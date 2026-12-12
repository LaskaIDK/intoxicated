# Native FreeBSD make. Building and packaging do not require root.
.PHONY: all build test package

all: build

build:
	cargo build --workspace --release --locked

test:
	cargo test --workspace --release --locked

package: build
	/bin/sh packaging/freebsd/package.sh
