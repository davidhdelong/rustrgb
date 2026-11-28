# RustRGB

RustRGB is a bare-metal Rust firmware for revision 3 of the original ESP32 with 4 MB of flash. It controls a single solid GRBW LED strip with a local web interface and Alexa compatibility.

The firmware defaults to 270 LEDs on GPIO 16. Settings controls Wi-Fi, the Alexa device name, LED count, the current limit, and OTA updates. Power and color changes sweep inward from the strip ends over five seconds.

- [Build, flash, and update RustRGB](rust-native/README.md)
- [Earlier ESP-IDF-based build and LAN verification tool](rust-solid/README.md)

This project is derived from [WLED v16.0.1](https://github.com/wled/WLED/tree/v16.0.1) by Christian Schwinne and the WLED contributors. See [LICENSE](LICENSE) for the original copyright notice and EUPL terms.
