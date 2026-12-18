#!/bin/sh
# Builds pounce.mcpb, the MCP Bundle Claude Desktop installs with one click and
# the MCP Registry lists, from a release's five binaries.
#
#   mcpb/build.sh <version> <folder with the release files> <output .mcpb>
#
# One bundle serves every system: a universal macOS binary, the Windows
# binary, and both Linux builds; launch.sh starts the right one on macOS and Linux.
set -eu

version=$1
assets=$2
out=$3
root=$(cd "$(dirname "$0")/.." && pwd)

if command -v lipo > /dev/null 2>&1; then
  lipo=lipo
elif command -v llvm-lipo > /dev/null 2>&1; then
  lipo=llvm-lipo
else
  echo "mcpb/build.sh: needs lipo (macOS) or llvm-lipo for the universal macOS binary" >&2
  exit 1
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/server"
"$lipo" -create "$assets/pounce-macos-arm64" "$assets/pounce-macos-x64" -output "$stage/server/pounce"
cp "$assets/pounce-windows-x64.exe" "$stage/server/pounce.exe"
cp "$assets/pounce-linux-x64" "$assets/pounce-linux-arm64" "$root/mcpb/launch.sh" "$stage/server/"
chmod 755 "$stage/server/pounce" "$stage/server/pounce-linux-x64" "$stage/server/pounce-linux-arm64" "$stage/server/launch.sh"
cp "$root/LICENSE" "$stage/"

# The version, and the tools the bundle lists by default (the cards toolset: the bundle's
# `toolsets` setting is empty). Taken from a binary that runs here, so the list cannot drift
# from the server; tests/golden/tools.json holds all three toolsets and must not be used.
listed=
# The staged copies: they have execute bits, which downloaded release artifacts lose.
for bin in "$stage/server/pounce" "$stage/server/pounce-linux-x64" "$stage/server/pounce-linux-arm64"; do
  if "$bin" --version > /dev/null 2>&1; then
    listed=$(printf '%s\n' '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' |
      env -u POUNCE_TOOLSETS TP_BASE_URL=https://example.invalid TP_TOKEN=placeholder "$bin" 2> /dev/null |
      jq -c '[select(.id == 2).result.tools[] | { name, description }]')
    break
  fi
done
if [ -z "$listed" ] || [ "$listed" = "[]" ]; then
  echo "mcpb/build.sh: no binary in $assets runs here, so the tool list cannot be read" >&2
  exit 1
fi
jq --arg v "$version" --argjson tools "$listed" \
  '.version = $v | .tools = $tools' \
  "$root/mcpb/manifest.json" > "$stage/manifest.json"

mcpb="npx -y @anthropic-ai/mcpb@2.1.2"
$mcpb validate "$stage/manifest.json"
$mcpb pack "$stage" "$out"
