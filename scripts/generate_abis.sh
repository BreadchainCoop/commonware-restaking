#!/usr/bin/env bash
# Regenerate the ABI JSON files consumed by the `sol!` bindings from the
# `contracts` submodule (BreadchainCoop/commonware-restaking-contracts).
#
# Requires: forge (Foundry), jq, and the submodule checked out:
#   git submodule update --init --checkout --recursive contracts
#
# Usage: scripts/generate_abis.sh
# To pick up new contract versions, bump the submodule commit, run this
# script, and commit both the submodule and the regenerated ABIs.
# The ghcr.io/breadchaincoop/eigenlayer image deploys its own build of these
# contracts: keep it on the same contracts commit as the submodule.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CONTRACTS="$ROOT/contracts"

if [ ! -f "$CONTRACTS/foundry.toml" ]; then
    echo "error: contracts submodule is not checked out." >&2
    echo "run: git submodule update --init --checkout --recursive contracts" >&2
    exit 1
fi

for tool in forge jq; do
    command -v "$tool" >/dev/null || { echo "error: $tool not found" >&2; exit 1; }
done

# <contract source path relative to contracts/>:<contract name>  <output path relative to repo root>
ABIS=(
    "src/AvsServiceManagerWrapper.sol:AvsServiceManagerWrapper bindings/abis/AvsServiceManagerWrapper.abi.json"
    "lib/eigenlayer-middleware/src/BLSApkRegistry.sol:BLSApkRegistry bindings/abis/BLSApkRegistry.json"
    "lib/eigenlayer-middleware/src/unaudited/BLSSigCheckOperatorStateRetriever.sol:BLSSigCheckOperatorStateRetriever bindings/abis/BLSSigCheckOperatorStateRetriever.json"
    "src/examples/Counter.sol:Counter examples/counter/bindings/abis/Counter.json"
)

cd "$CONTRACTS"
for entry in "${ABIS[@]}"; do
    read -r contract out <<<"$entry"
    echo "==> $contract -> $out"
    forge inspect "$contract" abi --json | jq --indent 4 . >"$ROOT/$out"
done
