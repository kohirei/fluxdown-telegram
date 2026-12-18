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
version=$(node -p "require('./manifest.json').version")
identity=$(node -p "require('./manifest.json').identity")
name="${identity#*@}"
if [ -f "${identity}-${version}.fxplug" ]; then
  mv "${identity}-${version}.fxplug" "${name}-${version}.fxplug"
fi
npx --yes fluxdown-plugin-sdk validate
