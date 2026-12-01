#!/usr/bin/env bash
# Import the original precompiled Clavis package into the unified package pipeline.
set -euo pipefail

dest="${1:?usage: download-clavis-release.sh PACKAGE_DIRECTORY}"
repo='wxmyyds/quickshell'
for tool in curl jq bsdtar sha256sum awk; do
    command -v "$tool" >/dev/null || { echo "::error::Missing tool: $tool" >&2; exit 1; }
done
workdir="$(mktemp -d "${RUNNER_TEMP:-/tmp}/clavis-release.XXXXXX")"
trap 'rm -rf -- "$workdir"' EXIT
curl_args=(--fail --silent --show-error --location --proto '=https' --tlsv1.2)
curl "${curl_args[@]}" "https://api.github.com/repos/$repo/releases/latest" -o "$workdir/release.json"
jq -e '.draft == false and .prerelease == false' "$workdir/release.json" >/dev/null
tag="$(jq -er '.tag_name' "$workdir/release.json")"
[[ "$tag" =~ ^v[1-9][0-9]{3}\.[1-9][0-9]?\.[1-9][0-9]?(\.[1-9][0-9]*)?$ ]] || {
    echo "::error::Invalid Clavis release tag: $tag" >&2; exit 1;
}
version="${tag#v}"
# Select exactly one x86_64 package from the release resolved above; never use a
# mutable /latest/download URL after resolving the tag, or select debug packages.
filename="$(jq -er --arg prefix "clavis-shell-$version-" '
    [.assets[].name | select(startswith($prefix))
     | select(ltrimstr($prefix) | test("^[1-9][0-9]*-x86_64[.]pkg[.]tar[.]zst$"))]
    | if length == 1 then .[0] else error("Expected exactly one Clavis x86_64 binary") end
' "$workdir/release.json")"
jq -e '[.assets[] | select(.name == "SHA256SUMS")] | length == 1' "$workdir/release.json" >/dev/null
base="https://github.com/$repo/releases/download/$tag"
curl "${curl_args[@]}" "$base/SHA256SUMS" -o "$workdir/SHA256SUMS"
expected="$(awk -v filename="$filename" '$2 == filename { count++; hash=$1 }
    END { if (count != 1) exit 1; print hash }' "$workdir/SHA256SUMS")"
[[ "$expected" =~ ^[0-9a-f]{64}$ ]] || { echo '::error::Invalid package SHA-256' >&2; exit 1; }
curl "${curl_args[@]}" "$base/$filename" -o "$workdir/$filename"
(cd "$workdir" && printf '%s  %s\n' "$expected" "$filename" | sha256sum --check --status)
bsdtar -xOf "$workdir/$filename" .PKGINFO > "$workdir/PKGINFO"
field() {
    awk -F ' = ' -v key="$1" '$1 == key { count++; value=$2 }
        END { if (count != 1 || value == "") exit 1; print value }' "$workdir/PKGINFO"
}
pkgrel="${filename#clavis-shell-$version-}"
pkgrel="${pkgrel%-x86_64.pkg.tar.zst}"
[[ "$(field pkgname)" == clavis-shell && "$(field pkgver)" == "$version-$pkgrel" && "$(field arch)" == x86_64 ]] || {
    echo '::error::Release filename and .PKGINFO name/version/architecture disagree' >&2; exit 1;
}
# Preserve the upstream package bytes and pkgrel. OCI validation checks the zstd
# frame and archive again before publishing; this step never invokes makepkg.
mkdir -p "$dest"
install -m644 "$workdir/$filename" "$dest/$filename"
printf 'Imported %s from https://github.com/%s/releases/tag/%s (SHA-256 %s)\n' "$filename" "$repo" "$tag" "$expected"
