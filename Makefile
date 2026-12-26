# Entry point for local checks. CI (.github/workflows/ci.yml) runs the same targets:
# each CI job runs one make target, and `make check` runs all of them.
# Requires: bash, git, make, rustup (rust-toolchain.toml pins the version) and cargo-deny.
# db-test also needs a PostgreSQL with the roles of scripts/db/init-roles.sql (`make db-up` starts one with docker compose).
SHELL := bash
# pipefail: a failure on the left of a pipe must fail the recipe.
.SHELLFLAGS := -eu -o pipefail -c
.DEFAULT_GOAL := help

.PHONY: help check hygiene-check rust-test rust-lint rust-deny db-up db-down db-test

help:
	@echo "Before committing"
	@echo "  make check           run every check below (CI runs the same ones)"
	@echo "  make hygiene-check   block credentials and secret files (.env, keys, certificates) from the git index"
	@echo "  make rust-test       run the tests of every crate"
	@echo "  make rust-lint       check formatting and run clippy with warnings as errors"
	@echo "  make rust-deny       check advisories, licenses, sources and banned crates"
	@echo "  make db-test         run the PostgreSQL tests (needs the three KB_*_DATABASE_URL variables)"
	@echo ""
	@echo "Local database"
	@echo "  make db-up           start PostgreSQL with docker compose (127.0.0.1:5432), then:"
	@echo "                       set -a; source .env.example; set +a"
	@echo "  make db-down         stop it and delete its data"

# CI job: hygiene
hygiene-check:
	bash scripts/hygiene-check.sh

# CI job: rust-test
rust-test:
	cargo test --workspace --locked

# CI job: rust-lint
rust-lint:
	cargo fmt --all --check
	cargo clippy --workspace --all-targets --all-features --locked -- -D warnings

# CI job: rust-deny
rust-deny:
	cargo deny check

# Local database. Not part of `check`: it starts a container.
db-up:
	docker compose up -d --wait

db-down:
	docker compose down --volumes

# CI job: db-test
db-test:
	@for name in KB_OWNER_DATABASE_URL KB_API_DATABASE_URL KB_WORKER_DATABASE_URL; do \
		if [ -z "$${!name:-}" ]; then \
			echo "$$name is not set. Run 'make db-up', then 'set -a; source .env.example; set +a' (or export the values from .env.example), and try again." >&2; \
			exit 1; \
		fi; \
	done
	cargo test -p kb-service --features db-tests --locked

# Add each new check here and as a CI job listed in ci-ok's needs.
check: hygiene-check rust-test rust-lint rust-deny db-test
