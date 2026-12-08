#!/bin/bash
# Installs what the apps need to compile. Runs once, on the build disk only,
# so the disk used for testing stays small and clean.
set -euxo pipefail
export DEBIAN_FRONTEND=noninteractive
NODE=v24

sudo apt-get update -q
sudo -E apt-get install -qy --no-install-recommends build-essential pkg-config cmake xz-utils file \
  libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libxdo-dev libssl-dev \
  libasound2-dev patchelf

cd /tmp
base=https://nodejs.org/dist/latest-$NODE.x
curl -fsSLO $base/SHASUMS256.txt
tarball=$(awk '/linux-x64.tar.xz$/ { print $2 }' SHASUMS256.txt)
curl -fsSLO "$base/$tarball"
grep " $tarball\$" SHASUMS256.txt | sha256sum -c
sudo tar -xJf "$tarball" -C /usr/local --strip-components=1 --no-same-owner
rm "$tarball" SHASUMS256.txt

curl --proto '=https' -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
# uv manages Python for AI Workplace.
curl --proto '=https' -fsSL https://astral.sh/uv/install.sh | env UV_INSTALL_DIR="$HOME/.cargo/bin" sh
echo CABIN-TOOLCHAIN-OK
