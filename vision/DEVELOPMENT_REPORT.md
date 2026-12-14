# RustRGB Vision development report

The release build, Rust tests, and simulated display check below were run against the committed Vision and firmware source at revision `a697ae3`. Vision has been built and exercised locally with simulated capture and loopback output. Hardware commissioning remains pending.

## Source and deliverables

| Location | Contents |
| --- | --- |
| `src/` | V4L2, synthetic and JPEG replay sources, sampling and processing worker, calibration engine, Axum dashboard API, configuration and RGB1 output |
| `web/` | Camera preview and controls, paired television display, calibration editor, LED layout, color, settings and diagnostics |
| `tests/` | Rust tests, JPEG fixtures, loopback mock controller and simulated WebSocket display |
| `assets/calibration.mp4` | Numbered offline calibration patterns |
| `examples/` | Processing benchmark and offline video generator |
| `config/` and `deploy/` | Simulation config, production config, service unit, installer and removal script |

The capture worker reads a single source, maps LED zones through a piecewise-affine calibration mesh, and processes sparse samples in linear light. Its output path applies regional and global color controls, temporal filtering and RGB1 encoding. A replaceable snapshot feeds the dashboard and preview. The calibration server coordinates pairing, sequence acknowledgments, settling and averaged camera samples independently of the administrator tab.

## Development verification

- The locked release build succeeded. The local executable is `target/release/rustrgb-vision` beneath this directory.
- All 56 Rust tests passed, covering configuration, geometry, camera fixtures and recovery, color, bars, network framing and the web API.
- The simulated display client passed against the release binary. It verified pairing, viewport rejection, heartbeat expiry and server-driven grid, Gray-code and color scans.
- A three-second 1920 × 1200 synthetic run produced 181 RGB1 packets for 181 processed frames at approximately 60 packets per second. Packets went to a loopback mock receiver.
- At revision `8fefac1`, a local injected replay read stall caused the debug binary to exit with status 1 after 10.06 seconds. The test ran with UDP disabled and no service manager.

The [processing benchmark](README.md#processing-benchmark) records median, P95 and P99 for all 16 resolution and LED-count combinations. On the development host, P99 ranged from 12.64 to 156.51 microseconds for the timed post-decode path. These figures exclude camera transport, decoding, the dashboard and physical LED latency.

A local V4L2 discovery check found the host's integrated Microdia webcam (USB ID `0c45:6738`) at 480 Mbit/s. Vision listed MJPEG and YUYV and 18 controls while running with synthetic capture. The ELP AR0234 camera was absent.

A temporary copy of the packaged service unit passed `systemd-analyze verify` with its executable path pointed at the local release build. The packaged configuration also validated with port 8081, and a temporary synthetic run answered on that port over loopback. Port 8080 was occupied by another service on the development host. Vision was stopped after the check and the service unit was not installed.

## Remaining validation and limitations

- Verify the real camera's advertised and negotiated modes, USB link, lens coverage, usable pixel density and V4L2 control behavior. Camera selection and mode changes currently take effect on restart.
- Verify pairing and fullscreen rendering on the target TV, desktop and mobile browsers. The simulated client verifies the protocol. The prior headless Chrome smoke test did not complete.
- Check boundary diagnostics against actual TV overscan, browser obstructions and mounting gaps. Check SDR and HDR appearance and regional color correction against independent reference patterns.
- Verify RGB1 output on the physical controller, measure end-to-end latency and run the extended stability test on the intended host. Automatic restart by the installed supervisor remains unverified.

The [installation instructions](README.md#prepare-for-future-installation) cover build, installation, calibration credentials and rollback. The [hardware test plan](HARDWARE_TEST_PLAN.md) covers commissioning in order. Deployment and physical testing require separate authorization.
