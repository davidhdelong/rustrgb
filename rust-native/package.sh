#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
bootloader="${1:?Pass a 4 MB ESP32 bootloader built with OTA rollback enabled}"
cargo build --release --locked
target="${CARGO_TARGET_DIR:-target}/xtensa-esp32-none-elf/release"
mkdir -p firmware
espflash save-image --skip-update-check --chip esp32 --min-chip-rev 3.0 --flash-mode dio \
  --flash-freq 40mhz --flash-size 4mb --bootloader "$bootloader" --partition-table partitions.csv \
  --target-app-partition ota_0 --merge --skip-padding "$target/wled-solid-native" \
  firmware/wled-solid-native-esp32-4mb.bin
cd firmware
python3 - <<'PYTHON'
import hashlib
from pathlib import Path

merged = Path("wled-solid-native-esp32-4mb.bin")
image = merged.read_bytes()
partitions = image[0x8000:0x8c00]
assert image[0x1000] == image[0x10000] == 0xe9
assert partitions[:2] == b"\xaa\x50" and len(image) < 0x1d0000
app = image[0x10000:]
assert b"wled-solid-native\0" in app[80:112]
assert hashlib.sha256(app[:-32]).digest() == app[-32:]
Path("wled-solid-native-ota.bin").write_bytes(app)
merged.write_bytes(image.ljust(0x394000, b"\xff"))
PYTHON
sha256sum wled-solid-native-esp32-4mb.bin wled-solid-native-ota.bin > SHA256SUMS
