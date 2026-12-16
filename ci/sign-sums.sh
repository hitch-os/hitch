#!/usr/bin/env bash
# Sign FILE with Hitch's release key (minisign 2, SLH-DSA): writes FILE.minisig, then checks it
# against the public key in the repo, assets/keys/hitch-release.pub, which the app also carries.
# The key and its password come from the MINISIGN_KEY and MINISIGN_PASSWORD secrets.
set -euo pipefail

file=${1:?usage: sign-sums.sh FILE}
root=$(cd "$(dirname "$0")/.." && pwd)
pub="$root/assets/keys/hitch-release.pub"
: "${MINISIGN_KEY:?MINISIGN_KEY is not set}"
: "${MINISIGN_PASSWORD:?MINISIGN_PASSWORD is not set}"

# The official build, checked against its published SHA-256.
version=2.0.1
sha=a6e6f0eb5affcd13b730fcd04acc0537c9260ef03eee0b510af2c35255c4273d
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL -o "$tmp/minisign.tar.gz" \
    "https://github.com/jedisct1/minisign/releases/download/$version/minisign-$version-linux.tar.gz"
echo "$sha  $tmp/minisign.tar.gz" | sha256sum -c --quiet -
tar -xzf "$tmp/minisign.tar.gz" -C "$tmp" --warning=no-unknown-keyword minisign-linux/x86_64/minisign
minisign=$tmp/minisign-linux/x86_64/minisign

(umask 077 && printf '%s\n' "$MINISIGN_KEY" > "$tmp/release.key")
printf '%s\n' "$MINISIGN_PASSWORD" |
    "$minisign" -S -s "$tmp/release.key" -m "$file" -x "$file.minisig" \
        -t "hitch ${GITHUB_REF_NAME:-unreleased} $(basename "$file")" >/dev/null
rm -f "$tmp/release.key"
"$minisign" -V -p "$pub" -m "$file" -x "$file.minisig"
