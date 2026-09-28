#!/bin/sh
# Cyclomatic complexity of every function in `src`, from rust-code-analysis-cli.
# It prints the function count, the mean, the largest value, and the five most complex functions.
# Install the tool once with: cargo install rust-code-analysis-cli --locked
set -eu
rust-code-analysis-cli --metrics --paths "${1:-src}" --output-format json | jq -rs '
  [ .[] as $file | $file | .. | objects | select(.kind? == "function")
    | {name: "\($file.name):\(.start_line) \(.name)", cc: .metrics.cyclomatic.sum} ]
  | sort_by(-.cc) as $all
  | "functions \($all | length)",
    "mean cyclomatic \((($all | map(.cc) | add) / ($all | length)) * 100 | round / 100)",
    "max cyclomatic \($all[0].cc)",
    ($all[:5][] | "  \(.cc)  \(.name)")'
