include ../../toolchain.mk

.DEFAULT_GOAL := build

all: test

test:
	cargo test --locked

build: check-toolchain
	$(CONTRACT_BUILD)

fmt:
	cargo fmt --all --check

clean:
	cargo clean
