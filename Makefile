export CARGO_BUILD_JOBS ?= 4
RUST_TEST_THREADS ?= 1

.PHONY: build
build:
	$(MAKE) -C native build
	cargo build

.PHONY: check
check: build
	nix fmt -- --ci
	python3 tools/check-format.py
	cargo clippy --all-targets -- -D warnings
	python3 tools/check-rules.py
	cargo test -- --test-threads=$(RUST_TEST_THREADS)
	nix build --option cores $(CARGO_BUILD_JOBS) --max-jobs 1
	python3 tools/check-package.py result/bin/leanwake

.PHONY: audit
audit:
	lake -d audit build --wfail

.PHONY: format
format:
	nix fmt
