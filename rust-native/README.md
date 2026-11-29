# WLED Solid bare-metal Rust

This build targets the ESP32 revision 3 hardware with 4 MB of flash. Its application uses `esp-hal` for GPIO and SPI DMA, `esp-radio` for Wi-Fi, Embassy for TCP/IP, and `esp-storage` for flash. The application and HTTP handlers are Rust with no ESP-IDF application runtime. Espressif's Wi-Fi radio libraries, chip ROM, and second-stage bootloader are vendor components. The embedded web pages use HTML forms and CSS.

The default setup is 270 SK6812-compatible RGBW pixels on GPIO 16 with a 2,000 mA current limit. The output uses 800 kbit/s timing and 32-bit GRBW byte order (green, red, blue, white). The web page controls a single solid RGBW strip and uses the same WLED Dual white-channel behavior. Alexa discovery preserves the original MAC-based identity. Settings lets you change the name Alexa sees, view uptime and the current IP, try a new Wi-Fi network, and upload firmware. The controller tries a new network for up to 40 seconds before reconnecting to the previous Wi-Fi.

Set the number of connected pixels in **Settings → LED strip**. The controller keeps your existing count of 270 by default and accepts 1–600 pixels. The same section lets you set the estimated current limit from 1 to 4,000 mA. Both settings take effect immediately and survive reboots. When the limit is below estimated idle draw, the LEDs go dark and the controller still reports idle draw.

Choose a profile in **Settings → LED strip → Color calibration**.

- **Off (WLED Dual)** uses the standard rendering.
- **Measured yellow and orange** keeps the TV wall calibration. Pure yellow uses 30% less green before gamma correction, and orange retains the slight green boost measured at 50% brightness. It uses WLED Dual for automatic white.
- **Full RGB (SK6812 datasheets)** maps sRGB and Hue xy colors to estimated SK6812 RGB drive using an RGB color matrix. It uses the RGB emitters for automatic color output. The White slider still controls the dedicated white emitter explicitly. This profile estimates typical emitters and can look different on different strips.

The firmware preserves the existing calibration selection on upgrade and saves the new selection across reboots. The full RGB matrix uses wavelengths of 625, 523 and 468 nm and the average of the published luminous-intensity midpoints for each channel. The CIE observer data converts those values to XYZ, and the sRGB specification sets the target RGB primaries. [Normand SK6812 RGBW datasheet](https://www.normandled.com/upload/201805/SK6812RGBX-XX%20Datasheet.pdf) · [BTF-LIGHTING specifications](https://exhibitorsearch.messefrankfurt.com/images/original/document_downloads/10000016202601/508802/1769759081255_208731075.pdf) · [CIE observer data](https://cie.co.at/datatable/cie-1931-colour-matching-functions-2-degree-observer) · [sRGB reference](https://www.w3.org/Graphics/Color/srgb)

Power, color, and brightness changes take five seconds and sweep from both physical ends of the strip toward the center.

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
