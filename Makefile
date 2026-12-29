# Entry point for local checks. CI (.github/workflows/ci.yml) runs the same targets:
# each CI job runs one make target, and `make check` runs all of them.
# Requires: bash, git, make, rustup (rust-toolchain.toml pins the version) and cargo-deny.
# db-test also needs a PostgreSQL with the roles of scripts/db/init-roles.sql (`make db-up` starts one with docker compose).
SHELL := bash
# pipefail: a failure on the left of a pipe must fail the recipe.
.SHELLFLAGS := -eu -o pipefail -c
.DEFAULT_GOAL := help

.PHONY: help check hygiene-check rust-test rust-lint rust-deny db-up db-down db-test baseline baseline-prepare baseline-claude baseline-script-test

help:
	@echo "Before committing"
	@echo "  make check           run every check below (CI runs the same ones)"
	@echo "  make hygiene-check   block credentials and secret files (.env, keys, certificates) from the git index"
	@echo "  make rust-test       run the tests of every crate"
	@echo "  make rust-lint       check formatting and run clippy with warnings as errors"
	@echo "  make rust-deny       check advisories, licenses, sources and banned crates"
	@echo "  make db-test         run the PostgreSQL tests (needs the three KB_*_DATABASE_URL variables)"
	@echo "  make baseline-script-test   self-test of the Claude Code baseline runner (no network, no claude)"
	@echo ""
	@echo "Local database"
	@echo "  make db-up           start PostgreSQL with docker compose (127.0.0.1:5432), then:"
	@echo "                       set -a; source .env.example; set +a"
	@echo "  make db-down         stop it and delete its data"
	@echo ""
	@echo "Baseline (crates/kb-baseline; not part of check)"
	@echo "  make baseline-prepare OUT=<dir>   write what a reviewer may see for each corpus case into <dir>"
	@echo "  make baseline [RUNS=<dir>]        score the runs in <dir> against the thresholds (default: the synthetic runs)"
	@echo "  make baseline-claude OUT=<dir> RUNS=<dir>"
	@echo "                                    review each prepared case in <dir> with Claude Code (costs money, uses your login)"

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

# Baseline for the knowledge base (#4). Not part of `check` and not a CI job: a real baseline needs
# runs of an external model. Without RUNS it scores the synthetic runs, which only proves the pipeline.
BASELINE_DIR := crates/kb-baseline
RUNS ?= $(BASELINE_DIR)/fixtures/runs
# Passed through the environment so the shell never expands what the path contains.
export RUNS

baseline-prepare:
	@if [ -z "$${OUT:-}" ]; then \
		echo "OUT is not set. Run 'make baseline-prepare OUT=<empty directory>'." >&2; \
		exit 1; \
	fi
	cargo run -q -p kb-baseline --locked -- prepare $(BASELINE_DIR)/fixtures/cases "$$OUT"

baseline:
	cargo run -q -p kb-baseline --locked -- report $(BASELINE_DIR)/fixtures/cases "$$RUNS" --thresholds $(BASELINE_DIR)/thresholds.json --format markdown

# Real model runs with the local Claude Code; see "Run with Claude Code" in crates/kb-baseline/README.md.
# RUNS must be given here: its default is the synthetic runs, which must never be overwritten.
baseline-claude:
	@if [ -z "$${OUT:-}" ] || [ "$(origin RUNS)" = "file" ]; then \
		echo "Run 'make baseline-prepare OUT=<dir>' first, then 'make baseline-claude OUT=<dir> RUNS=<new directory outside the repository>'." >&2; \
		exit 1; \
	fi
	python3 -I $(BASELINE_DIR)/scripts/claude-review.py "$$OUT" "$$RUNS"

# CI job: baseline-script-test. Checks the runner's answer validation, measurements and directory
# rules with fake data; it never starts claude and needs no network.
baseline-script-test:
	python3 -I $(BASELINE_DIR)/scripts/claude-review.py --self-test

# Add each new check here and as a CI job listed in ci-ok's needs.
check: hygiene-check rust-test rust-lint rust-deny db-test baseline-script-test
