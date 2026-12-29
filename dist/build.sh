#!/bin/sh
# Builds the static binaries of a release and their checksums into target/dist.
set -e
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-target}
# Messages of panics hold the paths of sources: those of this machine are nobody's business.
RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo --remap-path-prefix=$PWD=tsr"
export RUSTFLAGS
mkdir -p "$target/dist"
for arch in x86_64 aarch64; do
	cargo build --release --locked -p tsr --target "$arch-unknown-linux-musl"
	install -m 755 "$target/$arch-unknown-linux-musl/release/tsr" "$target/dist/tsr-linux-$arch"
done
cd "$target/dist"
sha256sum tsr-linux-x86_64 tsr-linux-aarch64 | tee SHA256SUMS
