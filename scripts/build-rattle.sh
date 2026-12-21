#!/bin/bash
# build-rattle.sh RATTLE_FOLDER [COMPILER]
#
# Builds dist/gatus-relay-linux-x86_64 with a bootstrapped Rattle checkout (its `rattle/` folder), without
# Bazel. COMPILER defaults to build/rattle there. No proof is checked: the link is `--unproved`.
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
rattle=$(cd "$1" && pwd)
compiler=$(realpath "${2:-$rattle/build/rattle}")
mkdir -p "$here/dist"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$rattle"
source bootstrap/steps.sh            # for `compile`, which knows the library's crates and their order
compile "$compiler" "$work" library/std

common=(--library-crates core,os,access,heap,global,alloc,std --crate-name relay)
interfaces=() objects=()
for crate in core os access heap global alloc std; do
  interfaces+=(--interface "$work/$crate.interface" --codegen-interface "$work/$crate.codegen-interface")
  objects+=("$work/$crate.object")
done
# The proved register, which the relay's other code links against.
ledger=(--library-crates core,os,access,heap,global,alloc,std --crate-name ledger "${interfaces[@]}")
for step in interface codegen-interface; do
  "$compiler" "$step" "${ledger[@]}" --output "$work/ledger.$step" "$here/ledger/src/lib.rt"
done
"$compiler" object "${ledger[@]}" --output "$work/ledger.object" --baseline "$here/ledger/src/lib.rt"
interfaces+=(--interface "$work/ledger.interface" --codegen-interface "$work/ledger.codegen-interface")
objects+=("$work/ledger.object")
"$compiler" object "${common[@]}" --output "$work/relay.object" "${interfaces[@]}" --baseline "$here/src/main.rs"
"$compiler" link "${common[@]}" --output "$work/relay.link" --unproved "$work/relay.object" "${objects[@]}"

out=gatus-relay-linux-x86_64
install -m 755 "$work/relay.link" "$here/dist/$out"
cd "$here/dist" && sha256sum "$out" | tee "$out.sha256"
