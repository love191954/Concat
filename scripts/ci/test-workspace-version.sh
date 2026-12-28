#!/usr/bin/env bash
set -euo pipefail
read_version() { bash scripts/ci/workspace-version.sh; }
for eol in $'\n' $'\r\n'; do
  actual=$(printf '%s%s' '[other]' "$eol" 'version = "9.9.9"' "$eol" \
    '[workspace.package]' "$eol" 'version = "1.2.3"' "$eol" | read_version)
  [[ "$actual" == 1.2.3 ]]
done
for bad in '' 'version = "wrong"' $'version = "1.2.3"\nversion = "4.5.6"'; do
  if printf '%s\n' '[workspace.package]' "$bad" | read_version; then exit 1; fi
done
