#!/bin/sh
# In a debian:trixie container: the tests, the package, and the package installed and checked.
set -e
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends build-essential ca-certificates curl git dpkg-dev libavcodec-dev libavutil-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
. "$HOME/.cargo/env"
git config --global --add safe.directory '*'
cargo test --release --locked
sh packaging/deb.sh
apt-get install -y ./packages/glove-nearby_*.deb
glove-nearby --version
glove-nearby-screen --version
[ -f /etc/xdg/autostart/glove-nearby.desktop ]
echo "Package checked."
