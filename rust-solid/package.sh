#!/usr/bin/env bash
set -euo pipefail

cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
cargo build --release --locked --target xtensa-esp32-espidf

target="${CARGO_TARGET_DIR:-target}/xtensa-esp32-espidf/release"
mkdir -p firmware
espflash save-image --skip-update-check --chip esp32 --flash-mode dio --flash-freq 40mhz \
  --flash-size 4mb --bootloader "$target/bootloader.bin" \
  --partition-table "$target/partition-table.bin" --merge --skip-padding \
  "$target/wled-solid" firmware/wled-solid-esp32-4mb.bin
cd firmware
sha256sum wled-solid-esp32-4mb.bin > SHA256SUMS
