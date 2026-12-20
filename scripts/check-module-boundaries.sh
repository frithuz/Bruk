#!/usr/bin/env bash
# Cargo expands workspace inheritance and renames. Inspect declarations instead
# of resolved edges so even inactive targets and optional dependencies count.
set -euo pipefail

repo="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
root="$repo"
if [[ $# == 2 && $1 == --root ]]; then
  root=$2
elif [[ $# != 0 ]]; then
  echo "usage: $0 [--root WORKSPACE]" >&2
  exit 2
fi

cargo metadata --format-version 1 --no-deps --locked --offline --manifest-path "$root/Cargo.toml" |
  "$repo/node_modules/.bin/jq" -er '
    def allowed:
      if . == "factory-module-api" then []
      elif . == "factory-module-protocol" then ["factory-module-api"]
      elif . == "factory-module-sdk" then ["factory-module-api", "factory-module-protocol"]
      elif . == "factory-acp" then ["factory-module-api"]
      elif startswith("factory-module-") then ["factory-module-api", "factory-acp"]
      else empty end;

    def declaration:
      (if .target then "target.\(.target)." else "" end) as $target
      | (if .kind then "\(.kind)-" else "" end) as $kind
      | (if .rename then " (as `\(.rename)`)" else "" end) as $alias
      | "[\($target)\($kind)dependencies]\($alias)";

    def rule:
      if .allowed == [] then "No Bruk dependencies allowed."
      else "Allowed Bruk dependencies: \(.allowed | join(", "))." end;

    .workspace_root as $root
    | .workspace_members as $ids
    | [.packages[]
       | select(.id as $id | $ids | index($id))
       | . + {allowed: (.name | allowed)}] as $checked
    | [
        if any($checked[]; .name == "factory-module-api") then empty
        else "factory-module-api is not a workspace member" end,
        ($checked[] as $crate
         | $crate.dependencies[]
         | select(.name | startswith("factory-"))
         | select(.name as $name | $crate.allowed | index($name) == null)
         | ($crate.manifest_path | ltrimstr($root + "/")) as $manifest
         | "\($crate.name) depends on \(.name) in \(declaration) of \($manifest). \($crate | rule)")
      ] as $errors
    | if $errors == [] then
        "Module crate boundaries hold for \($checked | length) crate(s): \($checked | map(.name) | sort | join(", "))"
      else
        "Module crate boundaries are broken:\n  - \($errors | join("\n  - "))\nSee man/modules/crate.md.\n" | halt_error(1)
      end
  '
