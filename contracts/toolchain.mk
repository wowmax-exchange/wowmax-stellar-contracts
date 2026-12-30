# Shared by every Makefile that builds a contract. The wasm is reproducible
# only with these exact tools, so a build with anything else is refused rather
# than left to produce a hash nobody can match.
#
# rustup installs the right compiler by itself from rust-toolchain.toml. The
# rustc check covers machines without rustup, and a RUSTUP_TOOLCHAIN override.

STELLAR_CLI_VERSION := 26.0.0
RUST_VERSION := $(shell sed -n 's/^channel = "\(.*\)"/\1/p' \
	$(dir $(lastword $(MAKEFILE_LIST)))../rust-toolchain.toml)

CONTRACT_BUILD = stellar contract build --locked

.PHONY: check-toolchain
check-toolchain:
	@found=$$(stellar --version 2>/dev/null | awk 'NR==1 {print $$2}'); \
	if [ "$$found" != "$(STELLAR_CLI_VERSION)" ]; then \
		echo "error: Stellar CLI $(STELLAR_CLI_VERSION) is required, found $${found:-none}" >&2; \
		echo "       cargo install --locked stellar-cli@$(STELLAR_CLI_VERSION)" >&2; \
		exit 1; \
	fi
	@found=$$(rustc --version 2>/dev/null | awk '{print $$2}'); \
	if [ "$$found" != "$(RUST_VERSION)" ]; then \
		echo "error: Rust $(RUST_VERSION) is required, found $${found:-none}" >&2; \
		exit 1; \
	fi
