#!/bin/bash
# prove.sh RATTLE_FOLDER [dev]
#
# Checks the proofs of ledger/ with a bootstrapped Rattle checkout (its `rattle/` folder) and Bazel. The first
# run also checks Rattle's own logic and library. `dev` rechecks only what changed, and gives no verdict.
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
package=$(cd "$1" && pwd)/gatus_relay_ledger
mkdir -p "$package"
rsync -a --delete --exclude=/Cargo.toml --exclude=/build.rs --exclude=/target "$here/ledger/" "$package/"
cd "$package"
if [ "${2:-}" = dev ]; then
  exec bazel run :ledger.dev
fi
bazel build :ledger
echo "ledger: every proof checks."
