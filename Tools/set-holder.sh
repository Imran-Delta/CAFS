#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary
# Replaces "Sen" in copyright notices. Run on `stage`, before the PR to main.
# The name comes from $HOLDER; if that is unset, the script asks.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
if [[ -z ${HOLDER:-} ]]; then
  [[ -t 0 ]] || { echo "set HOLDER: no terminal to ask on" >&2; exit 1; }
  read -rp 'Copyright holder: ' HOLDER
fi
[[ -n $HOLDER ]] || { echo "empty name" >&2; exit 1; }
esc=$(printf '%s' "$HOLDER" | sed 's/[\/&]/\\&/g')
{ git grep -lzE '(Copyright|FileCopyrightText).* Sen' || true; } |
  xargs -0 -r sed -i -E "s/((SPDX-FileCopyrightText:|Copyright( \(c\))?) 2026(-2027)?,? )Sen\b/\1$esc/"
git diff --stat
