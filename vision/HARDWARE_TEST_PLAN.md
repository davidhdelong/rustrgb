# ELP AR0234 hardware validation

Run after the camera arrives and installation is authorized. Keep LED output disabled through calibration. Record the host and firmware versions, USB path, selected camera mode and profile revision for each run.

1. **USB enumeration.** Run `lsusb` and `v4l2-ctl --list-devices`. Match the vendor/product and serial, if available, to the chosen `/dev/v4l/by-id` path.
2. **Link speed.** Check the camera's branch in `lsusb -t`. Confirm the negotiated link is SuperSpeed, typically shown as 5000M for this class of device. Record the cable and hub.
3. **Capabilities.** Run `v4l2-ctl -d DEVICE --all`, `--list-ctrls-menus` and `--list-formats-ext`. Record controls, frame sizes, compressed/raw formats and discrete or ranged frame rates.
4. **Actual modes.** Stream each candidate native mode for at least a minute. Include 1920 × 1200 and each useful rate the device advertises. Record negotiated format, delivered FPS, errors and frame gaps.
5. **Lens coverage.** Use a pattern of known angles or dimensions to measure usable horizontal field of view. Repeat for the modes of interest to check whether any crop the sensor.
6. **Focus.** Display fine alternating detail. Record the nearest useful focus and the minimum detail resolved in the nearest and farthest screen regions.
7. **Mount position.** Center the camera above the 98-inch screen with the lens 152.4 mm forward of the screen surface. Measure lens position and screen width and height.
8. **Tilt.** Adjust downward tilt while viewing the camera preview. Mark the mount position so it can be restored.
9. **Visibility.** Show the boundary pattern. Verify that all four edges and corners remain visible in the chosen mode. Record missing or obscured regions.
10. **LED-zone resolution.** Show a fine grid and inspect each sampling region. Check that its sample coordinates cover multiple distinct usable pixels. Record compressed or blurred areas.
11. **Exposure and white balance.** Display steady neutral gray and use **Measure and lock camera settings** where available. Confirm manual exposure and white balance are active. Change to a bright and then a dark pattern and confirm that the reported exposure and temperature stay fixed. Inspect highlights for clipping and dark regions for noise. Record exposure, gain and white balance.
12. **Flicker.** Measure regional luma over time with fixed camera controls at candidate exposures. Test 1/30, 1/60, 1/120 and 1/240 second where supported. Compare dark, midlevel and bright screen content.
13. **Geometry.** Pair the fullscreen browser display and verify its reported dimensions and aspect ratio. Use the boundary pattern to inspect overscan and screen obstruction. Run the automatic marker sequence, check pause, resume, cancel and restart, correct ambiguous points manually and validate the mesh. Repeat display pairing and pattern rendering on the target TV, a desktop browser and a mobile browser. Play the downloaded MP4 from USB to verify the manual fallback. Use interstitial marker positions to estimate interpolation error between grid points.
14. **Regional color.** Measure black, white, gray and primary and secondary patterns. Inspect regional variation and compare corrected output against an independent held-out pattern. If available, use a colorimeter for absolute white-point validation.
15. **LED layout.** Count actual LEDs on every edge, record strip direction and starting index, mark gaps, and confirm channel order against the controller. On the LED layout page, use **Identify LED** on the first and last index of each edge and on both sides of any gap. Confirm that only the selected index lights in red, then verify that the normal output resumes after the two-second pulse and after using **Stop identification**.
16. **Controller communication.** With hardware tests authorized, enable output at a low brightness/current limit. Check destination, packet cadence, per-edge ordering, disconnect behavior and fallback to the controller's local settings.
17. **SDR and HDR.** Play representative scenes for each. Verify bright highlights, dim scenes, neutral content, saturated primaries and color changes across viewing angles.
18. **Bars.** Test letterboxing, pillarboxing, subtitles inside bars, aspect-ratio changes and dark scene transitions. Record crop accuracy and how long the app takes to acquire or release a crop.
19. **Latency.** Film the TV and LEDs together with a camera fast enough to resolve the target latency. Use repeated abrupt changes in a known region. Report median and tail latency separately from application processing time.
20. **Stability.** Run multiple hours with normal content, varying brightness and preview clients joining and leaving. Unplug and reconnect the USB camera. Check stale-frame behavior, recovery time, memory, CPU, frame counters and network errors.

If any region remains optically invisible, record the affected screen coordinates and physical LED indexes. Try moving the lens farther forward, adjusting its height or tilt, or changing crop mode and lens. Revalidate after any adjustment. Leave unmapped regions visible as missing in the report.
