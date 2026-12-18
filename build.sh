#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")"

target="native/target"
cargo test --locked --release --manifest-path native/Cargo.toml --target-dir "$target"
cargo build --locked --release --manifest-path native/Cargo.toml --target-dir "$target"

mkdir -p bin
cp "$target/release/telegram-core" bin/telegram-core
chmod +x bin/telegram-core

npx --yes fluxdown-plugin-sdk pack
npx --yes fluxdown-plugin-sdk validate
