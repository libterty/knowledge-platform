# Entry point for local checks. CI (.github/workflows/ci.yml) runs the same targets:
# each CI job runs one make target, and `make check` runs all of them.
# Requires: bash, git, make, rustup (rust-toolchain.toml pins the version) and cargo-deny.
SHELL := bash
# pipefail: a failure on the left of a pipe must fail the recipe.
.SHELLFLAGS := -eu -o pipefail -c
.DEFAULT_GOAL := help

.PHONY: help check hygiene-check rust-test rust-lint rust-deny

help:
	@echo "Before committing"
	@echo "  make check           run every check below (CI runs the same ones)"
	@echo "  make hygiene-check   block credentials and secret files (.env, keys, certificates) from the git index"
	@echo "  make rust-test       run the tests of every crate"
	@echo "  make rust-lint       check formatting and run clippy with warnings as errors"
	@echo "  make rust-deny       check advisories, licenses, sources and banned crates"

# CI job: hygiene
hygiene-check:
	bash scripts/hygiene-check.sh

# CI job: rust-test
rust-test:
	cargo test --workspace --locked

# CI job: rust-lint
rust-lint:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --locked -- -D warnings

# CI job: rust-deny
rust-deny:
	cargo deny check

# Add each new check here and as a CI job listed in ci-ok's needs.
check: hygiene-check rust-test rust-lint rust-deny
