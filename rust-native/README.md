# RustRGB firmware

This build targets the ESP32 revision 3 hardware with 4 MB of flash. Its application uses `esp-hal` for GPIO and SPI DMA, `esp-radio` for Wi-Fi, Embassy for TCP/IP, and `esp-storage` for flash. The application and HTTP handlers are Rust with no ESP-IDF application runtime. Espressif's Wi-Fi radio libraries, chip ROM, and second-stage bootloader are vendor components. The embedded web pages use HTML forms, CSS, and a bundled script for live controls.

The default setup is 270 SK6812-compatible RGBW pixels on GPIO 16 with a 2,000 mA current limit. The output uses 800 kbit/s timing and 32-bit GRBW byte order (green, red, blue, white). The web page controls a single solid RGBW strip. Alexa discovery preserves the original MAC-based identity. Settings lets you change the name Alexa sees, view uptime and the current IP, try a new Wi-Fi network, and upload firmware. The controller tries a new network for up to 40 seconds before reconnecting to the previous Wi-Fi.

Set the number of connected pixels in **Settings → LED strip**. The default is 270 and the supported range is 1–387 pixels. On upgrade, previously saved counts from 388 to 600 are capped at 387, and the startup frame turns off the remaining pixels.

**Current limit (mA)** sets the total estimated limit from 1 to 4,000 mA. **Pixel current at full RGBW (mA)** sets the active draw of one addressable pixel with all four channels fully on, from 1 to 1,000 mA. It defaults to 55 mA. For example, a strip rated at 20 mA per channel uses 80 mA per pixel. The model divides the value equally among the four channels, scales it by their output levels, and adds 1 mA per pixel at idle plus 120 mA for the controller. The same model drives the current limiter and reported estimate in both color modes. Changes apply immediately and survive reboots. When the limit is below the estimated idle draw, the LEDs go dark and the controller still reports idle draw.

On power-on, a rainbow sweeps inward from both ends, a white burst travels from the center to the ends, and the strip fades into the selected color over five seconds. Power-off and ordinary color or brightness changes use a five-second inward sweep. All animations respect the current limit.

Enable **Settings → LED strip → 80 FPS animation** to target 80 FPS and use 12-bit internal RGBW color processing on strips up to 283 pixels. A fixed blue-noise mask spreads fractional brightness steps irregularly across the strip, so a steady color holds the same spatial pattern. Each LED still receives 8-bit GRBW channel values, and each frame obeys the configured current limit. The setting takes effect immediately, and both modes preserve the five-second duration. The default and the fallback for 284–387 pixels are 60 FPS and standard 8-bit processing.

The Light page previews edits and sends them when you release a slider, choose a color, or toggle power. It refreshes from the controller so Alexa changes appear while the page is open. Ordinary settings save in place. Wi-Fi changes and firmware updates show their restart status on a separate page. With JavaScript disabled, the controls still work through the forms.

### White LED temperature

For regular RGB colors, a white level of zero moves the shared gamma-corrected RGB intensity to the dedicated white LED. A positive white level uses the specified white intensity alongside the original RGB values. Set RGB to `#000000` for dedicated white only.

Set **Settings → LED strip → White LED temperature (K)** to the white rating of your strip, from **2400 to 10000 K**. Alexa white-temperature commands use this value to estimate the RGB and white mix. The setting is saved across reboots. Leave the temperature blank to use the default white mixes. [SK6812 RGBW datasheet](https://www.normandled.com/upload/201805/SK6812RGBX-XX%20Datasheet.pdf) · [CIE observer data](https://cie.co.at/datatable/cie-1931-colour-matching-functions-2-degree-observer)

## Install and connect

Use a USB connection for the first install from stock WLED or from the first Rust build. Keep the full stock flash backup. Verify the checksum in `firmware/SHA256SUMS`, then write the merged image at address zero.

```sh
(cd firmware && sha256sum -c SHA256SUMS)
python3 -m esptool --chip esp32 --port /dev/ttyUSB0 write_flash 0x0 firmware/wled-solid-native-esp32-4mb.bin
```

Join the controller's `WLED-Solid-…` Wi-Fi with password `12345678` and open `http://192.168.4.1/`. Enter the 2.4 GHz home Wi-Fi name and password. The controller restarts, tries the network, and prints its assigned IP on the USB serial console at 115200 baud. A normal reset keeps the saved settings. To start the setup portal again, hold BOOT for at least six seconds while the controller is running and release it. That clears Wi-Fi and preserves the Alexa name and update key.

On a LAN that already resolves a name for the controller, the web forms also work through a single-label hostname or a local alias ending in `.local`, `.lan`, `.home.arpa`, or `.test`.

## Update over Wi-Fi

The USB serial console prints a per-controller firmware update key at startup. Save the key somewhere private so subsequent uploads only need Wi-Fi. Open Settings on the controller, enter the key, choose `firmware/wled-solid-native-ota.bin`, and upload it. The bootloader keeps the previous application slot available if the new app cannot start. Uploads use the local HTTP interface and are intended for a trusted network.

You can also post the OTA file to `/update` as `application/octet-stream` with the update key in the `X-WLED-Update-Key` header.

## Build

Install the ESP Rust toolchain, `xtensa-esp32-elf-gcc` and espflash 4.x. Supply an ESP32 DIO 40 MHz bootloader with `CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE=y` and partition table offset `0x8000`. The script uses the project partition table and emits separate USB and OTA images. [ESP-IDF OTA rollback](https://docs.espressif.com/projects/esp-idf/en/v5.3.2/esp32/api-reference/system/ota.html)

```sh
./package.sh /path/to/rollback-enabled-esp32-bootloader.bin
```

To preserve a custom display name or WLED JSON device ID when rebuilding an existing installation, set `RUSTRGB_NAME` or `RUSTRGB_DEVICE_ID` in the package command environment. Defaults are WLED Solid and the device MAC, respectively. Alexa discovery and light IDs are derived from the hardware MAC.
