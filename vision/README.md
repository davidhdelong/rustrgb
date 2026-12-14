# RustRGB Vision

RustRGB Vision is a headless Linux service that maps a USB camera image to the physical LEDs around a television. It runs on the CPU and serves its control pages directly from the Rust executable.

## Develop and simulate

Use stable Rust with Cargo and the host C linker. On Ubuntu, install the `build-essential` package when preparing a development host. `v4l-utils` and `usbutils` are useful for hardware inspection later. Application builds use Rust libraries for V4L2 access and JPEG decoding.

From the repository root:

```sh
cargo build --locked --release --manifest-path vision/Cargo.toml
cargo test --locked --manifest-path vision/Cargo.toml
cargo clippy --locked --manifest-path vision/Cargo.toml --all-targets -- -D warnings
cargo fmt --manifest-path vision/Cargo.toml --check
vision/target/release/rustrgb-vision --config vision/config/simulation.json
```

Open `http://SERVER_LAN_IP:8080/`. By request, Vision listens on all IPv4 interfaces. The dashboard is open and calibration commands require an administrator key. Use it on the trusted LAN. Browser mutations check the request origin when present. If another application uses port 8080, set `web_port` to a free port such as 8081 and use that port in the dashboard URL. Set `web_bind` to a particular local address if you need to choose an interface, or to `127.0.0.1` for development on one computer. Vision requires no external cloud service.

The simulation config leaves UDP output disabled. The dashboard shows camera and LED previews and frame counters. The Camera page lists V4L2 devices, USB identity and stable paths where available, supported capture modes, and controls. To change capture mode, read the selected camera's capabilities, enter the format, dimensions and an advertised whole-number frame rate, then click **Validate and download configuration**. Start Vision with the downloaded config to use it. A device, format or resolution change clears the explicit calibration reference and disables UDP in the downloaded configuration so you can check coverage and calibrate first. Scalar controls for the configured device can be adjusted from the Camera page. The calibration editor can validate, save and activate geometry when `profile_directory` is set. On the TV, open `/calibration/display`. In the calibration editor, enter the administrator key, generate a pairing code and enter it on the TV. Then start **Find grid points automatically**. Review the result and correct missed points by freezing a new camera frame and placing points manually.

After geometry validation, the Calibration page can also measure black, color and grayscale patches on a 7 × 5 grid. Apply the result during the current run or export the `color.regional` settings block for startup configuration. The Color page compares pre-correction samples with LED output and can temporarily disable or restore the regional correction. Browser changes apply to the current run. Download settings and copy them into the configuration to keep them across restarts. Keep the camera exposure and white balance fixed for the measurement. On cameras that support the standard V4L2 controls, display a steady neutral-gray picture and click **Measure and lock camera settings** on the Camera page. Vision waits for the exposure and temperature readings to settle, switches to manual, reapplies the measured values and verifies the readback. If either setting fails, Vision attempts to restore the previous modes and manual values. Browser control edits apply to the current device session. After measuring and locking exposure and white balance, **Download configuration with measured lock** exports the controls for the selected startup camera. To restore settings on startup and reconnection, include an ordered `controls` array of `{"id": number, "value": number}` entries in a V4L2 camera configuration or named preset. Use the IDs and raw values reported by the camera capabilities API. Put the automatic/manual mode controls before the dependent manual values. Capture reports an error if the driver rejects a configured control.

The synthetic camera defaults to a nominal 98-inch, 2170 × 1220 mm screen with the lens 152.4 mm in front, 65 mm above the top edge, tilted down 55°, and a 200° equidistant horizontal field of view. To simulate a cropped view, set `camera.geometry.horizontal_fov_deg` to `115`. The geometry also accepts `screen_mm`, `distance_mm`, `above_mm`, `horizontal_offset_mm` and `tilt_deg`. Positive horizontal offsets move the mount to the right. Set `camera.seed` to control deterministic sensor noise. Profiles created with custom geometry are tied to that geometry and capture size.

To exercise recovery in simulation, add a `faults` object to the synthetic camera configuration. For example, `"faults": {"drop_every": 8, "outages": [{"start_ms": 2000, "duration_ms": 500}]}` drops every eighth frame and disconnects once for 500 ms. The outage schedule is measured from startup and survives reconnection.

For prerecorded input, use the `file` camera backend with a local path, the exact frame dimensions and a playback rate. Vision accepts a standalone JPEG or a raw stream of concatenated JPEG frames and loops at EOF. Frames must all use the configured dimensions. Keep output disabled when replaying files during development.

```json
{
  "version": 1,
  "camera": { "backend": "file", "path": "vision/tests/fixtures/solid.jpg", "size": [8, 8], "fps": 30 },
  "web_bind": "127.0.0.1",
  "output_enabled": false
}
```

## Pair a calibration display

Set `RUSTRGB_VISION_CALIBRATION_KEY` in Vision's process environment to a randomly generated 32–128 character key. For a local development run, generate one with `openssl rand -hex 24` and set the environment variable before launching Vision. Enter the same key in the calibration editor. Keep this key within the controlling browser and server. The display uses only the single-use code, which expires after two minutes. The general LAN dashboard remains open.

The display renders at the browser's fullscreen viewport size times its device pixel ratio. Vision compares that size with the browser-reported screen and withholds measurement when they differ by more than the rounding tolerance. This flags persistent browser chrome or an undersized viewport. Camera boundary tests can still detect clipping that the browser does not report. The server uses WebSocket heartbeats to revoke stale display connections. The WebSocket sends a new sequence identifier per pattern. The display acknowledges after two animation frames, then Vision waits for the configured settling time and averages the requested number of fresh camera frames. The Rust process advances a grid scan while the paired display and camera remain available, even when the administration page is closed. Use **View server scan** to reattach. Pause interrupts the current measurement, resume remeasures the black baseline, and restart discards the current scan results. Use cancel to retain completed points and stop the sequence. The display reports rendered dimensions, and the editor flags a mismatch from the target 16:9 aspect ratio and missing camera edge observations. With a validated geometry profile, **Show pattern** compares diagnostic patterns against the averaged camera image. The boundary check compares separate outer and inner lines along each edge. It reports a missing outer line as possible overscan and a local gap as a possible overlay or obstruction. Sparse calibration coverage and low contrast have separate results.

For manual calibration on a device without a compatible browser, download **Calibration video** from the calibration or manual pattern page. The 1080p H.264 MP4 contains 49 numbered patterns at three seconds each. Use the printed IDs to find the boundary, marker, Gray-code, gray and color references. The video is intended for visual checks and manual measurements. Rebuild it with `python3 vision/examples/make_calibration_video.py` using Pillow and FFmpeg.

Run the simulated display against a local build with Node.js 22 or later.

```sh
cargo build --locked --manifest-path vision/Cargo.toml
node vision/tests/display-client.mjs
```

## How frames move through Vision

The worker reads a synthetic or V4L2 source, decodes to linear-light RGB, and samples the calibrated screen at a small number of precomputed camera coordinates per LED. It then applies color correction, time-based filtering and PWM encoding. The renderer uses the firmware's existing RGB1 framing. The ESP32 performs RGBW extraction, applies its brightness and limits current. Vision's default output transfer is linear, preserving that pipeline.

The LED layout editor shows the selected LED's actual camera sample pixels and allows edits to physical ordering, edge extents, custom screen areas and disabled LEDs. Download the draft and merge its `led_layout` array into the configuration to use it on startup. The array order is the controller's physical strip order. To check it, enter an active strip index and click **Identify LED**. Vision displays that LED in dim red for two seconds and temporarily turns the other LEDs off. The running layout and existing UDP output configuration determine which strip receives the command. **Stop identification** restores live output early. With UDP disabled, the result appears in the diagram only. Configure `sampling_depths`, `sampling_density` and `sampling_method` to adjust edge sampling.

For a count-based strip, set `corner_offsets` to four pairs of near-corner and far-corner fractions in top, right, bottom and left order. Each pair follows the clockwise direction along its edge. Set `bottom_center_gap` to the fraction of the bottom edge reserved for a gap. These options preserve the configured LED counts. Custom layouts can specify their own zone extents for irregular gaps.

The mesh stores observations on a normalized TV grid as camera-pixel coordinates. Two affine triangles per grid cell interpolate between observed points. Missing, inverted and excessively compressed triangles cannot contribute samples. LED regions are counted and ordered around physical edges, and sampling weights represent equal areas in normalized screen coordinates. Optional black-bar detection uses its own sparse calibrated grid and rebuilds LED offsets only when an acquired crop changes.

Set `on_camera_loss.mode` to `release`, `hold` or `fade`. Hold and fade also take `duration_ms` between 50 and 2000. Vision marks capture offline and clears its live preview immediately. For hold or fade, it sends the cached output briefly before returning control to the ESP32 and reopening the camera. Set `on_shutdown` to `release` to send a stop packet, or to `controller_timeout` to let the ESP32's normal timeout take effect.

The RGB1 controller accepts one fresh source address and session at a time. When switching from another capture application, stop it and allow the controller's 500 ms source timeout before enabling Vision. RGB1 has no receiver acknowledgment, so Vision's UDP send counter measures datagrams accepted by the host socket. Confirm that the controller is displaying Vision's output during commissioning.

Vision discards frames returned after the camera deadline and reopens capture. If the lighting worker makes no progress for ten seconds, Vision exits with an error so a supervisor can restart it. During a hard stall, the controller's receive timeout releases lighting.

The dashboard reads the latest completed snapshot through server-sent events. Preview generation is rate-limited and UI clients do not own camera or UDP buffers. Calibration uses a display acknowledgment, a timed settling period and one or more full-resolution frames. The marker detector compares the averaged image against a black baseline. When a V4L2 driver reports monotonic capture timestamps, Vision uses them for settling and flicker measurements. Other sources use the start of the read as a conservative time estimate. Optical calibration estimates screen and camera response and requires hardware validation. It does not replace colorimeter measurements or recover video metadata from the light emitted by the TV.

## Back up and validate configuration

Use **Settings** to edit the startup camera rate, controller destination, reconnect and shutdown behavior, log level, or listener address. The page validates and downloads the edited JSON. You can also download a backup of the startup configuration. The same page validates an imported JSON file and exports a normalized copy. Validate the copy locally to also check the selected calibration before replacing the startup file.

```sh
vision/target/release/rustrgb-vision --check-config /path/to/config.json
```

The check exits without starting live capture, binding HTTP, or connecting UDP. For file replay, it also decodes the first frame to verify the input and dimensions. With UDP disabled, a normal startup can fall back to preview when an explicitly configured calibration is unavailable or incompatible. Configuration checks and startup with UDP enabled still require that explicit profile to validate. To validate and atomically replace the startup file, run the following with access to its directory, then restart Vision.

```sh
vision/target/release/rustrgb-vision --apply-config vision-config-validated.json /path/to/config.json
```

Vision retains the previous valid configuration as `config.json.previous`. If the startup file is missing or damaged, Vision can start from that backup with UDP output disabled. Settings reports recovery, and the damaged file is available for inspection. To restore the backup explicitly, use it as the input to `--apply-config`. The command preserves the permissions of an existing destination. Save a copy of the profile directory separately to back up saved calibrations and the selected profile.

### Name and reuse capture and layout settings

Use **Settings** to choose a camera preset and LED layout. Enter a name in **Save camera preset as** to create a preset from the selected camera with the current frame rate. Use **Download configuration with named layout** in the LED layout editor to add and select the current draft under a name. An exported selection change disables UDP pending a check of calibration and strip order. Apply the downloaded file and restart Vision.

In JSON, `camera_profiles` maps names to the same values accepted by `camera`. Each entry in `led_layouts` can be an array of zones or an object with `zones`, `sampling_depths`, `sampling_density`, and `sampling_method`. Array entries use the global sampling settings. Set `active_camera_profile` and `active_led_layout` to select entries. Leave a selector null to use its inline settings. Choose a startup color preset in **Settings**, or set `active_color_profile` to a built-in profile or a name from `color_profiles`. Leave it null to use the inline `color` block. Saved television calibration profiles continue to be selected separately from the Calibration page.

## Prepare for future installation

Run these commands only when deployment is authorized. Build the release on the target or with a compatible x86-64 Linux toolchain and verify it on a development host first.

```sh
cargo build --release --locked --manifest-path vision/Cargo.toml
sudo vision/deploy/install.sh vision/target/release/rustrgb-vision
```

The installer creates the dedicated `rustrgb-vision` system account and copies the executable, service file and initial configuration. Existing configuration and profiles survive upgrades. The installer does not reload, start or enable the service.

1. Edit `/etc/rustrgb-vision/config.json`. Prefer the camera's stable path under `/dev/v4l/by-id/`. Select an advertised size, format and rate. Leave output disabled during camera and calibration checks.
2. Confirm that the camera node is readable and writable by the `video` group. The unit adds this group and permits V4L2 character devices while restricting other device access. Check a custom udev rule if the node is assigned to another group. Keep the physical device namespace available to the service. [systemd execution environment](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html)
3. On networks that filter traffic, allow inbound TCP on the configured `web_port` from your trusted LAN clients and outbound UDP only to your configured controller address and port. Verify that the router does not forward the dashboard outside the LAN.
4. Reload and start once for commissioning. Enable the service at boot only after the hardware checklist passes.

```sh
sudo systemctl daemon-reload
sudo systemctl start rustrgb-vision.service
journalctl -u rustrgb-vision.service -f
```

To enable calibration controls for the future systemd installation, create a root-only key file and add a service override. Run these commands on the host only when installation is authorized.

```sh
sudo sh -c 'umask 077; set -C; openssl rand -hex 24 > /etc/rustrgb-vision/calibration-key'
sudo systemctl edit rustrgb-vision.service
```

Put the following in the override. Start or restart Vision after saving it. Enter the key in the calibration editor when pairing a TV. Vision also accepts the environment variable for local development. [systemd credentials](https://systemd.io/CREDENTIALS/)

```ini
[Service]
LoadCredential=calibration-key:/etc/rustrgb-vision/calibration-key
```

For an upgrade, back up `/etc/rustrgb-vision/` and `/var/lib/rustrgb-vision/`, run the installer with the new executable, reload systemd and restart the service. The installer keeps the previous executable and unit as `.previous` files. For rollback, stop the service, restore both corresponding files and the configuration backup if its schema changed, then run `systemctl daemon-reload` and start the service again.

To remove the executable and unit, first run `sudo systemctl disable --now rustrgb-vision.service`, then run `sudo vision/deploy/uninstall.sh`. Configuration, the service account and saved profiles remain available for reinstallation.

## Read-only API and diagnostics

- `GET /healthz` reports whether the HTTP service is available.
- `GET /readyz` returns 503 until the camera has produced a valid frame.
- `GET /api/v1/mode` reports configured capture mode, store availability and the active profile.
- `GET /api/v1/cameras` lists Linux capture devices, and `GET /api/v1/cameras/{index}/capabilities` reports formats, frame intervals, and controls for `/dev/video{index}`.
- `POST /api/v1/cameras/{index}/capture-config` validates a JSON selection with `encoding`, `size` and `fps` against the camera and returns a configuration for startup.
- `GET /api/v1/status` returns current counters, preview revision, crop, per-LED output and the active identification index.
- `POST /api/v1/layout/{index}/identify` starts a two-second identification pulse. `DELETE /api/v1/layout/identify` ends it early.
- `GET /api/v1/events` serves the latest status as server-sent events.
- `GET /api/v1/preview.bmp` returns the latest reduced preview, or 503 while capture is unavailable.

- `GET /api/v1/resources` reports resident memory and process CPU as a percentage of one core, summed over Vision's threads.
- `GET /api/v1/diagnostics` returns a downloadable snapshot with mode, frame counters, resource use, layout coverage and recent events.

Set `log_level` to `info`, `warn`, or `error` to control the in-memory diagnostic log. It retains up to 128 entries and combines repeated reports within a short interval. The Diagnostics page exports those events and current counters as JSON.

On Linux, `POST /api/v1/camera/lock-color` measures and locks the active V4L2 camera and returns `exposure_us` and `temperature_kelvin`.

Administrators can use `GET /api/v1/calibration/scan` to read grid progress and observations. Post a command to the same route with `action` set to `start`, `pause`, `resume`, `restart`, or `cancel`. A new scan takes a `grid` of two point counts. The paired display handles acknowledgments independently of the administrator client. In the calibration editor, validate a geometry profile and select **Run Gray-code sweep** to show all 32 normal and inverted bit planes across both axes. The server records camera correlation for each pattern and reports the unmatched bits. The scan endpoint accepts a validated `profile` in place of `grid` to start this sweep. Set `color` to `true` with a geometry profile, or choose **Measure color patches**, to run the regional color scan. Vision validates patch response against the black baseline before fitting and reports rejected patches. The fit is available for review, export, or manual activation.

The calibration UI uses `/api/v1/calibration/validate` for coverage and profile validation, `/api/v1/calibration/pattern` for pattern exchange, and `/api/v1/calibration/profiles` to store and activate profiles. Requests use JSON. The pattern result endpoint returns 202 until settling and fresh camera capture complete. Profile files include the device path, pixel format and image dimensions, and can be exported or backed up independently.

If preview is unavailable, verify the selected V4L2 node and use `v4l2-ctl --list-formats-ext -d DEVICE` to compare the requested and advertised modes. If discovery works but capture repeatedly times out, check USB link speed, cable, exposure and capture format before increasing the timeout. If a subset of LEDs lacks coverage, verify visibility and pixel density in its calibrated zones.

For future physical checks, see [HARDWARE_TEST_PLAN.md](HARDWARE_TEST_PLAN.md).

## Processing benchmark

```sh
cargo run --release --locked --manifest-path vision/Cargo.toml --example benchmark_sampling
```

The release benchmark used an Intel Core i5-1245U on x86-64 Linux, a predecoded synthetic gradient, precomputed sampling offsets, 50 warmup frames and 500 timed frames per case. The times include calibrated black-bar detection, mean sampling, default color processing, temporal filtering and RGB1 encoding. Camera capture, decoding, preview generation, HTTP and UDP are outside the timed path. Values are microseconds per frame.

| Resolution | LEDs | Median | P95 | P99 |
| --- | ---: | ---: | ---: | ---: |
| 640 × 480 | 100 | 9.85 | 12.41 | 14.30 |
| 640 × 480 | 270 | 20.50 | 26.68 | 37.54 |
| 640 × 480 | 500 | 34.12 | 38.59 | 47.36 |
| 640 × 480 | 1000 | 64.09 | 76.07 | 89.66 |
| 1280 × 800 | 100 | 9.86 | 10.87 | 12.64 |
| 1280 × 800 | 270 | 21.68 | 24.76 | 30.47 |
| 1280 × 800 | 500 | 61.43 | 99.92 | 127.92 |
| 1280 × 800 | 1000 | 76.17 | 86.98 | 94.90 |
| 1920 × 1080 | 100 | 9.64 | 11.93 | 17.37 |
| 1920 × 1080 | 270 | 23.14 | 27.02 | 37.57 |
| 1920 × 1080 | 500 | 43.79 | 48.69 | 68.23 |
| 1920 × 1080 | 1000 | 78.61 | 91.81 | 107.05 |
| 1920 × 1200 | 100 | 9.25 | 12.31 | 15.58 |
| 1920 × 1200 | 270 | 23.26 | 31.86 | 44.58 |
| 1920 × 1200 | 500 | 44.00 | 48.50 | 60.25 |
| 1920 × 1200 | 1000 | 80.94 | 102.05 | 156.51 |

End-to-end latency requires the physical hardware procedure in [HARDWARE_TEST_PLAN.md](HARDWARE_TEST_PLAN.md).
