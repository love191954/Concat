#!/usr/bin/env bash
# Read only the workspace package, even when other tables have version keys.
set -eu
awk '
  { sub(/\r$/, "") }
  /^\[/ { package_section = ($0 == "[workspace.package]") }
  package_section && /^version[[:space:]]*=/ {
    split($0, fields, "\"")
    if (fields[2] !~ /^[0-9]+\.[0-9]+\.[0-9]+$/ || ++found != 1) exit 1
    version = fields[2]
  }
  END { if (found != 1) exit 1; print version }
'
