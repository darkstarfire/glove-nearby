# glove-nearby

Finds the other computers with [Glove](https://github.com/fabioaacarneiro/glove) on the local
network and pairs with them. It is the engine of Preferences ▸ Nearby Devices; it has no screen of
its own.

- **Finding:** mDNS and DNS-SD (`_glove._udp`). By default only the paired computers know who is
  announcing; everyone does while the Nearby Devices screen is open.
- **Pairing:** the same 6 digits on the two screens, confirmed on both. Each side commits to a random
  number before seeing the other's, so somebody in the middle cannot make the digits match.
- **One keyboard and mouse** (`src/input.rs`): two paired computers with a place beside each other keep
  a QUIC connection, and the compositor of each one gives and takes the input by a local socket. The
  motion goes in datagrams; one second of silence gives everything back. `tools/input_lab.py` is its
  bench.
- **What was copied, and files** (`src/files.rs`): what is copied goes along with the arrow, and files come
  only when they are pasted; files can also be sent, after a yes on the other side. `tools/files_lab.py`.
- **The desk of another computer on this monitor**, while the arrow is there, if the person allowed it on that
  computer: `src/screen.rs` joins the two ends of `glove-nearby-screen`, a program apart that has no key. The video
  is in `src/video.rs` and `src/video.c` (libavcodec, by the card: `libavcodec-dev` and `libavutil-dev` to build).
  `glove-nearby-screen --measure` says what the video card can do.
- **After that:** QUIC (TLS 1.3), and only the key that was kept is accepted.

The local socket and what it speaks: `src/service.rs`.

```sh
cargo test                      # false computers, somebody in the middle
cargo build && tools/lab.py     # computers of pretend, in isolated networks (no root)
tools/lab.py --netem            # the same, with 20 ms and 1% of loss
sh packaging/deb.sh             # packages/glove-nearby_VERSION_ARCH.deb
```

Firewall: UDP 53327 and 5353 (`ufw allow "Glove Nearby"`).
