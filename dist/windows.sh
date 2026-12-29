#!/bin/sh
# Builds tsr.exe and a zip with it into target/dist. Needs Docker, for the compiler, and zip.
set -e
cd "$(dirname "$0")/.."
mkdir -p "${CARGO_TARGET_DIR:-target}/windows" "${CARGO_TARGET_DIR:-target}/dist"
target=$(cd "${CARGO_TARGET_DIR:-target}" && pwd)
rust=$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)
docker build --tag tsr-windows --build-arg "RUST=$rust" - <<'EOF'
ARG RUST
FROM rust:$RUST-slim-trixie
RUN apt-get update \
	&& apt-get install -y --no-install-recommends gcc-mingw-w64-x86-64-win32 \
	&& rm -rf /var/lib/apt/lists/*
RUN rustup target add x86_64-pc-windows-gnu
EOF
# RUSTUP_TOOLCHAIN: else rustup would fetch the targets that rust-toolchain.toml lists.
docker run --rm --user "$(id -u):$(id -g)" \
	--volume "$PWD:/tsr:ro" --volume "$target/windows:/target" --workdir /tsr \
	--env CARGO_HOME=/target/cargo --env CARGO_TARGET_DIR=/target --env CARGO_BUILD_JOBS \
	--env RUSTUP_TOOLCHAIN="$rust" --env RUSTFLAGS="-C target-feature=+crt-static" \
	tsr-windows cargo build --release --locked -p tsr --target x86_64-pc-windows-gnu
exe=$target/windows/x86_64-pc-windows-gnu/release/tsr.exe
cp "$exe" "$target/dist/tsr-windows-x86_64.exe"
rm -f "$target/dist/tsr-windows-x86_64.zip"
zip -j "$target/dist/tsr-windows-x86_64.zip" "$exe" README.md LICENSE NOTICE LICENSES/*
zip -r "$target/dist/tsr-windows-x86_64.zip" docs
