#!/usr/bin/env bash
# Import original Arch release packages into the unified validation/publishing pipeline.
set -euo pipefail

dest="${1:?usage: download-release-packages.sh PACKAGE_DIRECTORY}"
package="$(basename -- "$dest")"
[[ "$package" =~ ^[a-z0-9][a-z0-9_-]*$ ]] || { echo '::error::Invalid package name' >&2; exit 1; }
for tool in curl jq bsdtar sha256sum awk; do
    command -v "$tool" >/dev/null || { echo "::error::Missing tool: $tool" >&2; exit 1; }
done
config="$dest/release.json"
# Read declarative JSON only; package metadata must never execute shell code.
jq -e '
    (keys | sort) == (["repository", "architectures", "checksums", "tag_pattern"] | sort)
    and (.repository | type == "string" and test("^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$"))
    and (.architectures | type == "array" and length > 0 and length == (unique | length)
         and all(.[]; . == "x86_64" or . == "aarch64"))
    and (.checksums | type == "string" and test("^[A-Za-z0-9][A-Za-z0-9._-]*$"))
    and (.tag_pattern | type == "string" and startswith("^v") and endswith("$"))
' "$config" >/dev/null
: "${GITHUB_TOKEN:?GITHUB_TOKEN is required for GitHub release metadata}"
repo="$(jq -r '.repository' "$config")"
checksums="$(jq -r '.checksums' "$config")"
tag_pattern="$(jq -r '.tag_pattern' "$config")"
mapfile -t arches < <(jq -r '.architectures[]' "$config")

workdir="$(mktemp -d "${RUNNER_TEMP:-/tmp}/release-packages.XXXXXX")"
trap 'rm -rf -- "$workdir"' EXIT
curl_args=(--fail --silent --show-error --location --proto '=https' --tlsv1.2 --connect-timeout 15 --max-time 180)
curl "${curl_args[@]}" -H "Authorization: Bearer $GITHUB_TOKEN" \
    -H "Accept: application/vnd.github+json" \
    "https://api.github.com/repos/$repo/releases/latest" -o "$workdir/release.json"
jq -e '.draft == false and .prerelease == false' "$workdir/release.json" >/dev/null
tag="$(jq -er '.tag_name' "$workdir/release.json")"
jq -en --arg tag "$tag" --arg pattern "$tag_pattern" '$tag | test($pattern)' >/dev/null || {
    echo "::error::Invalid $package release tag: $tag" >&2; exit 1;
}
# Every imported filename uses the release version, a positive pkgrel and a declared architecture.
version="${tag#v}"
[[ "$version" =~ ^[0-9]+(\.[0-9]+)+$ ]] || { echo '::error::Invalid release version' >&2; exit 1; }
jq -e --arg name "$checksums" '[.assets[] | select(.name == $name)] | length == 1' "$workdir/release.json" >/dev/null
base="https://github.com/$repo/releases/download/$tag"
curl "${curl_args[@]}" "$base/$checksums" -o "$workdir/SHA256SUMS"

field() {
    awk -F ' = ' -v key="$1" '$1 == key { count++; value=substr($0, index($0, " = ") + 3) }
        END { if (count != 1 || value == "") exit 1; print value }' "$workdir/PKGINFO"
}
filenames=()
package_version=''
for arch in "${arches[@]}"; do
    # Select exactly one original package per required architecture, never a debug package.
    filename="$(jq -er --arg prefix "$package-$version-" --arg arch "$arch" '
        [.assets[].name | select(startswith($prefix))
         | select(ltrimstr($prefix) | test("^[1-9][0-9]*-" + $arch + "[.]pkg[.]tar[.]zst$"))]
        | if length == 1 then .[0] else error("Expected exactly one release package for " + $arch) end
    ' "$workdir/release.json")"
    expected="$(awk -v filename="$filename" '$2 == filename { count++; hash=$1 }
        END { if (count != 1) exit 1; print hash }' "$workdir/SHA256SUMS")"
    [[ "$expected" =~ ^[0-9a-f]{64}$ ]] || { echo "::error::Invalid SHA-256 for $filename" >&2; exit 1; }
    curl "${curl_args[@]}" "$base/$filename" -o "$workdir/$filename"
    (cd "$workdir" && printf '%s  %s\n' "$expected" "$filename" | sha256sum --check --status)
    bsdtar -xOf "$workdir/$filename" .PKGINFO > "$workdir/PKGINFO"
    pkgrel="${filename#"$package-$version-"}"
    pkgrel="${pkgrel%-"$arch".pkg.tar.zst}"
    [[ "$(field pkgname)" == "$package" && "$(field pkgver)" == "$version-$pkgrel" && "$(field arch)" == "$arch" ]] || {
        echo "::error::Release filename and .PKGINFO name/version/architecture disagree: $filename" >&2; exit 1;
    }
    [[ -z "$package_version" || "$package_version" == "$version-$pkgrel" ]] || {
        echo '::error::All architectures must have the same package version and pkgrel' >&2; exit 1;
    }
    package_version="$version-$pkgrel"
    filenames+=("$filename")
    printf 'Verified %s from https://github.com/%s/releases/tag/%s (SHA-256 %s)\n' "$filename" "$repo" "$tag" "$expected"
done

# Commit the complete architecture set only after every upstream checksum and identity agrees.
# Preserve upstream bytes and pkgrel; the shared OCI publisher validates the zstd frames again.
for filename in "${filenames[@]}"; do
    install -m644 "$workdir/$filename" "$dest/$filename"
done
printf 'Imported %s %s (%s)\n' "$package" "$package_version" "${arches[*]}"
