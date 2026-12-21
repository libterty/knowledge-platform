# Entry point for local checks. CI (.github/workflows/ci.yml) runs the same targets:
# each CI job runs one make target, and `make check` runs all of them.
# Requires: bash, git, make.
SHELL := bash
# pipefail: a failure on the left of a pipe must fail the recipe.
.SHELLFLAGS := -eu -o pipefail -c
.DEFAULT_GOAL := help

.PHONY: help check hygiene-check

help:
	@echo "Before committing"
	@echo "  make check           run every check below (CI runs the same ones)"
	@echo "  make hygiene-check   block credentials and secret files (.env, keys, certificates) from the git index"
	@echo ""
	@echo "Lint and test targets are added with the first code."

# CI job: hygiene
hygiene-check:
	bash scripts/hygiene-check.sh

# Add each new check here and as a CI job listed in ci-ok's needs.
check: hygiene-check
