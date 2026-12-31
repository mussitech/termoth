#!/usr/bin/env bash
set -euo pipefail

repo_root="$(git rev-parse --show-toplevel)"
cd "$repo_root"

if [[ ! -d .githooks ]]; then
  echo "install-hooks: .githooks directory not found in $repo_root" >&2
  exit 1
fi

git config core.hooksPath .githooks

for hook in .githooks/pre-commit .githooks/pre-push; do
  if [[ ! -x "$hook" ]]; then
    echo "install-hooks: warning: $hook is not executable" >&2
  fi
done

echo "Configured git core.hooksPath=.githooks"
