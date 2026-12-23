#!/usr/bin/env bash
# Adds a signed APT repository with one .deb to a folder that is published as a website:
#   APT_GPG_KEY=<armored private key without a passphrase> scripts/build-apt-repo.sh DEB_DIR SITE_DIR
# Used by .github/workflows/pages.yml. Needs dpkg-deb, apt-ftparchive (apt-utils) and gpg.
set -euo pipefail

deb_dir=$1
site=$2
[ -n "${APT_GPG_KEY:-}" ] || { echo "APT_GPG_KEY is not set" >&2; exit 1; }

debs=("$deb_dir"/*.deb)
[ "${#debs[@]}" -eq 1 ] && [ -f "${debs[0]}" ] || { echo "expected one .deb in $deb_dir" >&2; exit 1; }

# A keyring of its own, so that key.gpg holds this key only and nothing stays behind.
GNUPGHOME=$(mktemp -d)
export GNUPGHOME
release=$(mktemp)
trap 'gpgconf --kill all || true; rm -rf "$GNUPGHOME" "$release"' EXIT
printf '%s\n' "$APT_GPG_KEY" | gpg --batch --quiet --import

mkdir -p "$site/pool/main" "$site/dists/stable/main/binary-amd64"
cp "${debs[0]}" "$site/pool/main/"
cd "$site"
apt-ftparchive packages pool > dists/stable/main/binary-amd64/Packages
gzip -kf dists/stable/main/binary-amd64/Packages
apt-ftparchive \
  -o APT::FTPArchive::Release::Origin=NoteDeck \
  -o APT::FTPArchive::Release::Suite=stable \
  -o APT::FTPArchive::Release::Codename=stable \
  -o APT::FTPArchive::Release::Components=main \
  -o APT::FTPArchive::Release::Architectures=amd64 \
  release dists/stable > "$release"
cp "$release" dists/stable/Release
chmod 644 dists/stable/Release
gpg --batch --yes --clearsign -o dists/stable/InRelease dists/stable/Release
gpg --batch --yes -abs -o dists/stable/Release.gpg dists/stable/Release
gpg --export > key.gpg
echo "APT repository with $(basename "${debs[0]}") added to $site"
