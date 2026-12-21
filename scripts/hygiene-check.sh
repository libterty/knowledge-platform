#!/usr/bin/env bash
# Block credentials and secret files from entering the repository.
#
# Scans the git index (tracked and staged files) for:
#   1. files that must never be committed (.env files, private keys and certificates)
#   2. strings that look like real keys or tokens
#
# This is a last safety net, not secret management. Once a key is pushed, treat it as leaked and
# rotate it; deleting it from history is too late. For example values, use the fake values from
# official documentation and put the word EXAMPLE on the same line.
#
# Output is "file" or "file:line" only, never the matched content, so the CI log does not leak it again.
set -euo pipefail

cd "$(git rev-parse --show-toplevel)"

bad=0

# 1. Forbidden files. .gitignore already ignores them; this also catches `git add -f`.
forbidden=$(git ls-files --cached -- \
    ':(glob)**/.env' ':(glob)**/.env.*' ':(exclude,glob)**/.env.example' \
    ':(glob)**/*.pem' ':(glob)**/*.key' ':(glob)**/*.p12' ':(glob)**/*.pfx' \
    ':(glob)**/id_rsa' ':(glob)**/id_ed25519' ':(glob)**/id_ecdsa')
if [ -n "$forbidden" ]; then
    echo "[error] Files that must not be committed (content not printed):"
    # shellcheck disable=SC2001  # indent line by line
    echo "$forbidden" | sed 's/^/  /'
    bad=1
fi

# 2. Secret patterns. One name and ERE per line, separated by a TAB.
PATTERNS="AWS access key	AKIA[0-9A-Z]{16}
private key	-----BEGIN ([A-Z]+ )?PRIVATE KEY-----
GitHub token	gh[pousr]_[A-Za-z0-9]{36}
GitHub fine-grained PAT	github_pat_[A-Za-z0-9_]{22,}
Slack token	xox[abpors]-[A-Za-z0-9-]{10,}
Google API key	AIza[0-9A-Za-z_-]{35}
Anthropic API key	sk-ant-[A-Za-z0-9_-]{20,}
OpenAI API key	sk-(proj-)?[A-Za-z0-9]{32,}
Atlassian API token	ATATT3[A-Za-z0-9_=-]{20,}"

while IFS="$(printf '\t')" read -r name regex; do
    [ -n "$regex" ] || continue
    # -e: the private key pattern starts with -, which would otherwise be read as an option.
    # Exit code 1 means no match; anything higher is git grep failing, which must fail the check.
    status=0
    raw=$(git grep --cached -nIE -e "$regex" -- . ':!scripts/hygiene-check.sh') || status=$?
    if [ "$status" -gt 1 ]; then
        echo "[error] git grep failed (exit code ${status}), pattern: $name"
        bad=1
        continue
    fi
    # The EXAMPLE filter needs the content, so filter first and then keep only "file:line".
    hits=$(printf '%s\n' "$raw" | grep -v 'EXAMPLE' | grep -v '^$' | cut -d: -f1,2 || true)
    if [ -n "$hits" ]; then
        echo "[error] Suspected ${name} (locations only, content not printed):"
        # shellcheck disable=SC2001  # indent line by line
        echo "$hits" | sed 's/^/  /'
        bad=1
    fi
done <<< "$PATTERNS"

if [ "$bad" = 0 ]; then
    echo "[ok] No credentials or secret files found."
else
    echo "If a match is a fake value, put the word EXAMPLE on that line. If it is real, rotate it first, then remove it."
fi
exit "$bad"
