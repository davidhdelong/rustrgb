# RustRGB tests and LAN verification

Build and flash the [bare-metal Rust firmware](../rust-native/README.md). The host tests in this directory compile the same light, Hue, settings, OTA metadata, and animation code as the controller.

Run from this directory with the stable Rust toolchain.

```sh
cargo test --locked
```

To verify the deployed firmware, substitute the controller's DHCP address. The first command reads the current state and checks Alexa multicast discovery. With `--exercise`, the script also sends RGBW and Hue commands and restores the original light settings.

```sh
python3 verify.py CONTROLLER_IP
python3 verify.py CONTROLLER_IP --exercise
```
