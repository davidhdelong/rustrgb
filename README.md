# RustRGB

RustRGB is a bare-metal Rust firmware for revision 3 of the original ESP32 with 4 MB of flash. It controls a single solid GRBW LED strip with a local web interface and Alexa compatibility.

The firmware defaults to 270 LEDs on GPIO 16. Settings controls Wi-Fi, the Alexa device name, LED count, the total current limit, the estimated current per pixel, the strip’s white LED temperature, and OTA updates. The five-second power-on animation sweeps a rainbow inward, then reveals the selected color and brightness from the center outward. Power-off, color, and brightness changes sweep inward. Animations target 60 FPS by default. For strips up to 283 LEDs, the 80 FPS option enables 12-bit internal color processing and a fixed blue-noise pattern that spreads fine brightness steps across the strip.

The TV Backlight dashboard previews edits as you make them and follows controller changes from Alexa and WLED clients. It applies changes when you choose a preset, release a slider, choose a color, or toggle power. Each preset remembers its brightness in the current browser. RGB or white-channel edits switch to Custom, and toggling power preserves the current look. Reference is an adjustable starting point for neutral-white SK6812 strips. Its dedicated white channel does not establish calibrated D65.

Settings shows the device uptime. LED strip and Alexa settings save without reloading the page.

With the White channel slider at zero, RGB colors use the dedicated white LED for the intensity shared by red, green, and blue. A positive white level lets you add white manually, even to saturated colors. The optional white LED temperature setting helps Alexa mix warm and cool whites. Enter the Kelvin rating of your strip under **Settings → LED strip**.

## Supported LEDs

Use individually addressable **SK6812 RGBW** pixels in **GRBW** order (green, red, blue, white), or compatible pixels with the same 800 kbit/s timing and 32-bit format. Check the datasheet for your exact part to confirm the byte order. The firmware sends one RGBW data stream on GPIO 16. Set the strip length in Settings from 1 to 387 pixels. [SK6812 RGBW specifications](https://www.normandled.com/upload/201805/SK6812RGBX-XX%20Datasheet.pdf)

## Build and test

- [Build, flash, and update RustRGB](rust-native/README.md)
- [Host tests and LAN verification tool](rust-solid/README.md)

This project is derived from [WLED v16.0.1](https://github.com/wled/WLED/tree/v16.0.1) by Christian Schwinne and the WLED contributors. See [LICENSE](LICENSE) for the original copyright notice and EUPL terms.

## Cinema Sync

[RustRGB Cinema Sync](cinema-sync/README.md) is a standalone Rust companion app that generates lighting tracks from selected movies and streams them to the controller during manual or Plex playback.

## Camera capture on Linux

The [RustRGB Camera Capture app](ambilight/app.py) uses a USB or built-in webcam to follow the colors around a TV or monitor. It requires Python 3 with Tkinter and FFmpeg with Video4Linux2 support. [FFmpeg webcam input documentation](https://ffmpeg.org/ffmpeg-devices.html#video4linux2_002c-v4l2)

1. On the controller, open **Settings → LED strip**, enable **Camera capture**, and click **Save capture setting**. Set the controller’s LED count to match the strip and turn the backlight on.
2. On the laptop, from the repository root, run `python3 ambilight/app.py`. Enter the controller’s local IP or hostname and use **Read from controller** to copy its LED count. If you change strips, enter the new count and click **Save LED count to controller**.
3. Select the webcam device and click **Start preview**. Click **Select screen** and mark the four visible corners in order from top-left, clockwise. Set the first LED’s corner and the strip direction as seen from in front of the TV.
4. Click **Start sending**. The controller’s master brightness and current limit still apply. **Stop sending**, loss of the stream, or disabling **Camera capture** returns to the normal light settings. The firmware ignores live colors while the backlight is off.

The app samples screen edges and sends only one set of RGB values per camera frame over UDP port **19447** on your LAN. The controller uses the latest valid frame and drops incomplete, out-of-order, or mismatched frames. At 387 LEDs the UDP payload is 1,173 bytes. Capture is disabled by default. Enable it on a trusted local network. Camera images stay on the laptop.
