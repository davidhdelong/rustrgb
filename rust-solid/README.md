# WLED Solid for WLED Solid

The [bare-metal Rust build](../rust-native/README.md) adds Settings, Wi-Fi setup with a fixed password, Alexa naming, and over-the-air updates.

This Rust firmware is based on a WLED v16.0.1 controller profile. It drives one 270-pixel SK6812-compatible RGBW strip on GPIO 16 in GRBW order. Its current estimator uses the existing 2,000 mA limit and 55 mA per pixel with all four channels at full output. Power-on starts with the strip off. Turning it on uses the dedicated white channel at brightness 128 until changed.

The local page and WLED JSON endpoints offer power, brightness, RGB and white. Alexa uses a MAC-derived bridge identity and light ID, with WLED Solid as the default name. Power, dimming, colors, and white temperature requests update the same solid light. Changes are immediate. A short press of the GPIO 0 button toggles the light. The controller uses 2.4 GHz Wi-Fi with DHCP and retries after disconnects. Audio reactivity, effects, presets, and streaming outputs are excluded.

White uses WLED's Dual mode. A nonzero White value drives the dedicated white channel and keeps the selected RGB values. At White zero, the firmware copies the lowest gamma-corrected RGB value to white and keeps all three RGB channels. For dedicated white only, set Color to black and raise White. Selecting a new Color resets the White slider to zero.

## Install using USB serial

Use the merged `firmware/wled-solid-esp32-4mb.bin` image for the 4 MB ESP32. It contains the bootloader, partition table, and app. Flash it at offset `0x0` over USB serial. This changes the partition layout, so keep a 4 MB backup to restore the original WLED firmware and settings. The backup contains your existing Wi-Fi configuration and belongs in a private location.

Run from `rust-solid` with esptool 4.x and replace the example port with the controller's port.

```sh
port=/dev/ttyUSB0
umask 077
(cd firmware && sha256sum -c SHA256SUMS) &&
  python3 -m esptool --chip esp32 --port "$port" read_flash 0x0 0x400000 wled-stock-backup.bin &&
  python3 -m esptool --chip esp32 --port "$port" write_flash 0x0 firmware/wled-solid-esp32-4mb.bin
```

If the controller needs manual bootloader entry, hold BOOT while pressing EN/RESET, then release BOOT before running esptool. After flashing, open a serial console at 115200 baud. Tap EN/RESET with BOOT released if you missed the setup message.

```sh
python3 -m serial.tools.miniterm "$port" 115200
```

1. Connect your phone or computer to the `WLED-Solid-…` Wi-Fi setup network using the temporary password printed in the serial console.
2. Open the setup address printed on the console, normally `http://192.168.4.1/`. Enter the home network's 2.4 GHz WPA-Personal credentials and select **Save and restart**.
3. Rejoin your home Wi-Fi and open the new address printed on the console. The controller requests a DHCP lease using its existing MAC, so check the address before reusing the old bookmark.
4. Turn on the strip and check white, red, green, blue, and dimming. Then ask Alexa to turn on **WLED Solid**, set it to 25%, and turn it off. Run Alexa device discovery if the existing device entry does not respond.
5. To check Wi-Fi recovery, briefly disconnect the access point and confirm the controller returns at its DHCP address with the same light state. Check that `/json/info` reports increasing uptime after reconnecting.

Run the LAN check from a machine on the same Wi-Fi subnet. Substitute the controller's current DHCP address. The optional second command turns the strip on briefly at low brightness, sends a Hue power command, and restores the original light settings. The Echo and visible strip checks still require the actual devices.

```sh
python3 verify.py 192.0.2.51
python3 verify.py 192.0.2.51 --exercise
```

To change Wi-Fi credentials, hold BOOT for six seconds **while the firmware is running** and then release it. The controller restarts into Wi-Fi setup.

To restore the original firmware, exit the serial console and flash the backup to the same controller.

```sh
python3 -m esptool --chip esp32 --port "$port" write_flash 0x0 wled-stock-backup.bin
```

## Build from source

Install the `esp` Rust toolchain with ESP32 support, `ldproxy`, and espflash 4.x. Load the environment printed by espup. This build pins ESP-IDF v5.3.2. For an installed ESP-IDF checkout, source its `export.sh` with the ESP Rust toolchain's Clang and `LIBCLANG_PATH` available. Run the package script to produce the merged binary and checksum. [ESP Rust toolchain installer](https://github.com/esp-rs/espup) · [ESP flashing tool](https://github.com/esp-rs/espflash)

```sh
./package.sh
cargo test --lib --locked --target x86_64-unknown-linux-gnu
```

The host tests cover WLED state changes, Alexa discovery and state handling, the LED byte order, and the current cap. The bundled image also has an ESP32 bootloader, factory app, and partition layout checked using Espressif tools. The physical strip, home network, and Echo must still be checked after flashing.
