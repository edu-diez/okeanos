#!/bin/sh
set -eu

if [ -z "${NODE_AUTH_TOKEN:-}" ]; then
  echo "NPM_TOKEN must be set to a token with publish access" >&2
  exit 1
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
npm pack "$1" --json --ignore-scripts --pack-destination "$tmp" > "$tmp/pack.json"

field() {
  node -e '
    const data = JSON.parse(require("node:fs").readFileSync(process.argv[1], "utf8"));
    const info = Array.isArray(data) ? data[0] : Object.values(data)[0];
    const value = info[process.argv[2]];
    if (typeof value !== "string" || !value) throw new Error("Missing package metadata");
    process.stdout.write(value);
  ' "$tmp/pack.json" "$1"
}

name=$(field name)
version=$(field version)
integrity=$(field integrity)
filename=$(field filename)

if npm view "$name@$version" dist.integrity --json --silent > "$tmp/remote.json"; then
  remote=$(node -e '
    const data = JSON.parse(require("node:fs").readFileSync(process.argv[1], "utf8"));
    const value = Array.isArray(data) && data.length === 1 ? data[0] : data;
    if (typeof value !== "string") throw new Error("Missing published integrity");
    process.stdout.write(value);
  ' "$tmp/remote.json")
  if [ "$remote" != "$integrity" ]; then
    echo "$name@$version already exists with different contents; refusing to publish" >&2
    exit 1
  fi
  echo "$name@$version is already published with matching integrity"
else
  npm publish "$tmp/$filename" --access public --ignore-scripts
fi
