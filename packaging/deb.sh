#!/bin/sh
# Makes the Debian package (packages/glove-nearby_<version>_<arch>.deb): /usr/bin/glove-nearby
# and its start with the session (it leaves at once if there is nothing for it to do).
set -e
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
case $(uname -m) in x86_64) a=amd64 ;; aarch64) a=arm64 ;; *) a=$(uname -m) ;; esac
cargo build --release --locked
tmp=$(mktemp -d)
install -Dm755 target/release/glove-nearby "$tmp/usr/bin/glove-nearby"
install -Dm755 target/release/glove-nearby-screen "$tmp/usr/bin/glove-nearby-screen"
install -Dm644 packaging/glove-nearby.desktop "$tmp/etc/xdg/autostart/glove-nearby.desktop"
install -Dm644 packaging/ufw "$tmp/etc/ufw/applications.d/glove-nearby"
install -Dm644 LICENSE "$tmp/usr/share/doc/glove-nearby/copyright"
mkdir -p "$tmp/DEBIAN"
printf '/etc/xdg/autostart/glove-nearby.desktop\n/etc/ufw/applications.d/glove-nearby\n' > "$tmp/DEBIAN/conffiles"
cat > "$tmp/DEBIAN/control" <<CTL
Package: glove-nearby
Version: $version
Architecture: $a
Maintainer: Fabio Carneiro <fabio@Aspire5>
Installed-Size: $(du -sk "$tmp" | cut -f1)
Depends: libc6, libavcodec61, libavutil59
Recommends: mesa-va-drivers
Section: net
Priority: optional
Homepage: https://github.com/fabioaacarneiro/glove-nearby
Description: finds and pairs with the other computers with Glove on the local network
 The engine of Preferences > Nearby Devices of Glove OS. It only stays running when
 there is a paired computer, or when everyone on the network may find this one.
CTL
mkdir -p packages
chmod 755 "$tmp"
dpkg-deb --root-owner-group -Zxz --build "$tmp" "packages/glove-nearby_${version}_$a.deb" >/dev/null
rm -rf "$tmp"
ls -l packages/
