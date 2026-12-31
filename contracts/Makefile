include toolchain.mk

SUBDIRS = adapters router deployer
.DEFAULT_GOAL := build

all: test

# One workspace-wide build first: adapter and deployer test suites import the
# .wasm artifacts of OTHER crates, so every artifact must exist before any
# suite compiles. Per-crate builds in sequence cannot satisfy that.
build: check-toolchain
	$(CONTRACT_BUILD)

test: build
	cargo test --workspace --locked
	$(MAKE) test-mainnet

# The router wasm just built, against the venue binaries live on mainnet. A
# separate workspace with a newer soroban-sdk; see mainnet-tests/README.md.
test-mainnet: build
	cd mainnet-tests/wasm && sha256sum --check --quiet SHA256SUMS
	cd mainnet-tests && cargo test --locked

# Compare the router wasm just built with the hash recorded in
# public/mainnet.contracts.json. Run it before a deployment: CI runs the same
# check, so a match means both machines produced the same bytes.
verify-wasm: build
	python3 scripts/wasm_hash.py check

# Record the router wasm just built as the next one to deploy.
record-wasm: build
	python3 scripts/wasm_hash.py record

fmt:
	@for dir in $(SUBDIRS) ; do \
		$(MAKE) -C $$dir fmt || break; \
	done

clean:
	cargo clean
