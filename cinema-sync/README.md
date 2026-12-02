# RustRGB Cinema Sync

Cinema Sync prepares lighting tracks from selected movie files and sends them to the RustRGB backlight during manual or Plex playback. The standalone Rust service uses FFmpeg for track generation, previews, and live fallback. It does not need a camera. The browser interface is included in the executable.

## Run on Linux or Windows

1. Install stable Rust and Cargo with [rustup](https://rustup.rs/). On Windows, install the Visual Studio C++ Build Tools when prompted by rustup.
2. Install [FFmpeg and FFprobe](https://ffmpeg.org/download.html) and make them available on PATH. On Debian or Ubuntu, install the `ffmpeg` package. On Windows, extract a current full FFmpeg build and add its `bin` directory to PATH. Check with `ffmpeg -filters` and `ffprobe -version`. The FFmpeg build needs `zscale` and `tonemap` for software HDR conversion. `libplacebo` with BT.2390 and a working Vulkan runtime is optional. Video decoding can use Intel Quick Sync or Linux VAAPI with compatible drivers and device permissions. Cinema Sync tries software if hardware initialization or decoding fails.
3. Start the app from this repository.

   ```sh
   cd cinema-sync
   cargo run --release --locked
   ```

4. Open [http://localhost:8080](http://localhost:8080). In **Settings**, enter one or more movie directories. Use absolute paths the app can read, including an OS-mounted network share. The default track directory is `tracks` relative to the working directory. The app saves settings to `config.json`, which can hold your Plex token. `CINEMA_SYNC_CONFIG` selects another file.

If another service uses port 8080, set `CINEMA_SYNC_LISTEN=0.0.0.0:8081` before launching and open port 8081 in the browser. In PowerShell, set it with `$env:CINEMA_SYNC_LISTEN = "0.0.0.0:8081"`. The override applies to the running process. Use the chosen port for the webhook and firewall rule.

The service is intended for a trusted LAN. Keep TCP 8080 off the public internet. Bind to `127.0.0.1:8080` if Plex webhooks and access from other devices are unnecessary. For webhooks, allow inbound TCP 8080 from the Plex server in the OS firewall. The laptop sends UDP to the controller on port 19447 by default, so it does not need an inbound rule for RGB1.

## Configure and verify the controller

In the RustRGB web UI, turn on the light and enable **Camera capture**. Stop the webcam sender before using Cinema Sync. The existing RGB1 receiver allows one sender at a time. Enter the controller’s LAN address in Cinema Sync. **Test connection** reads the firmware’s LED count, power, capture state, and port. Set top, right, bottom, and left LED counts to match the physical strip, using zero for any missing edge. The default is 128, 71, 0, 71 with clockwise wiring starting at the bottom-left corner.

Set the start corner to where the strip begins and set the direction as seen facing the screen. Use the start offset for a first pixel away from the corner. A centered bottom gap lets bottom pixels sample either side of a stand. The edge-color, single-edge, and moving-pixel patterns help check the layout. Save your settings before running a pattern. The manual UDP setting uses your configured count and port without the HTTP checks. The firmware still controls RGBW conversion, strip brightness, and the current limit.

## Prepare and play a movie

In **Movies**, browse a configured folder, select individual files, and click **Generate selected tracks**. You can inspect metadata or preview a specific movie position first. The preview shows the browser approximation of the source, the tone-mapped frame, the active picture, and the samples used to generate the lighting. **Processing** shows the queue, progress, and the decoder in use. On Linux, background FFmpeg decoding runs at lower CPU priority, while previews and live fallback use normal priority. Changes to generation settings take effect on a track when you regenerate it.

Click **Play** next to a ready movie to test with no Plex connection. The app plays the lighting track only. Use Now Playing to pause, seek, adjust intensity or offset, and stop. A positive offset advances the lights. For example, +100 ms makes the LEDs follow the lighting track 100 ms ahead of the reported video position. The browser perimeter shows RGB packets sent, before the controller applies physical limits. Stop sends the existing RGB1 stop packet. If the laptop disconnects, the firmware restores normal lighting after its stream timeout.

## Connect Plex

Enter the local Plex Media Server HTTP URL, typically `http://server-address:32400`, and an API token. Click **Test Plex and find devices** while the TV client is playing, select its ID, and save. Cinema Sync uses the selected client's exact media file. For different mount points, enter one mapping per line in the form `/server/movies => /mnt/movies` or `/server/movies => D:\Movies`. The local target must be accessible under a configured movie directory.

Enable **Automatic Plex** in Now Playing. If using [Plex webhooks](https://support.plex.tv/articles/115002267687-webhooks/), set the URL to `http://LAPTOP_LAN_IP:8080/api/plex/webhook`. Plex WebSocket playback notifications for the selected device trigger an immediate REST refresh. Webhooks can also wake the poller, and periodic polling continues if neither event feed is available. The service polls active sessions about once per second when Plex WebSocket heartbeats succeed and about four times per second if they fail. Idle polling is configurable. Some players repeat the same position for several seconds. Cinema Sync advances its local playback clock between fresh reports and applies small timing corrections gradually. Pausing Plex returns the controller to its normal bias lighting. Synchronized lighting resumes with playback. Short connection interruptions can freeze the current light. Use the offset setting to compensate for a consistent difference at the TV. If Plex identifies a readable movie without a usable saved track, Cinema Sync decodes a small buffer of lighting frames in memory. It resumes ordinary bias lighting while it waits for frames or if decoding falls behind. An ambiguous movie leaves ordinary bias lighting active. Manual playback has priority until it ends or you stop it.

## Color, cropping, and track storage

The processing pipeline honors source display aspect ratio and color tags. Untagged video uses BT.709 for HD, SD broadcast color defaults for SD, and generally limited levels for YUV. HDR10 PQ and HLG are tone mapped to BT.709 in higher precision, then converted to linear RGB PWM for RustRGB. Automatic HDR prefers libplacebo BT.2390. On compatible Linux systems it first tries VAAPI decoding with Vulkan tone mapping and scaling before downloading the small analysis frames. Dolby Vision Profile 7 uses software decoding after both Intel decode paths hung on a long encode. The BT.2390 path downscales its HDR10 base frames before tone mapping. During track generation, a 60-second decoder stall triggers a software retry or fails the job if software stalls. When supported by Quick Sync, it scales 10-bit HDR frames on the GPU before downloading them for BT.2390 tone mapping. If interop is unavailable or fails, Cinema Sync tries the existing decode and tone-mapping paths, including software Mobius. Hable and Reinhard are also available with the software backend. Its target nits, exposure, and highlight desaturation affect tone mapping. They do not calibrate the LEDs’ physical luminance. HDR10+ uses HDR10-compatible processing if dynamic metadata cannot be applied. Dolby Vision Profile 7 and Profile 8.1 can use a verified PQ base layer. Profile 5 is rejected.

Adaptive cropping uses evidence over nearby frames to move the sampling perimeter as the active picture changes. Fixed, manual, and disabled modes are also available. Dark scenes can retain the last confirmed crop, with the lighting still sampled from the actual picture. The source video is never changed.

A track consists of a JSON index and uncompressed `.amb` data with fixed-size frames. Defaults are 60 RGB zones at 24 FPS, or 180 bytes per frame and about 15.55 MB per hour. Playback of saved tracks reads frames incrementally without starting FFmpeg. A 270-pixel controller receives 822-byte RGB1 packets, about 158 kbps of payload at 24 FPS. Frame count, length, source path, size, timestamp, and a sampled fingerprint are checked before playback. The **Tracks** tab lists saved lighting files across movie folders, with their size, frame rate, and condition. You can play, regenerate, or delete tracks there. The job queue and viewer state are in memory. Settings and finished tracks persist on disk.

## Optional container

On a machine with Docker Compose, set `MOVIE_DIRECTORY` to the host movie folder and run `docker compose up --build` from this directory. Configure the movie directory as `/movies` in the app. Add read-only mounts for more roots. Settings and tracks persist in the `cinema-data` volume. The default container can use software encoding and decoding. To enable hardware decoding on Linux, pass the appropriate `/dev/dri` device and add the container user to the matching render group. Reach Plex and RustRGB at their LAN addresses from inside the container. On Linux, host networking is an alternative if container networking blocks the needed LAN access.

## Verification and performance

Run `cargo test --locked` and `cargo clippy --all-targets --locked -- -D warnings`. Tests include a loopback RGB1 receiver and FFmpeg-generated clips. A test receiver can also be used for development by setting the controller address and manual UDP port to a local listener.

On a 12th-generation Core i5-1245U with FFmpeg 8.0.1, a synthetic 12-second 4K HEVC PQ fixture generated a default lighting track in about 7.3 seconds using software decoding with libplacebo BT.2390. Auto decode attempted hardware and fell back to software on that setup. An 8-second manual playback sample sent 192 packets, with a median interval of 41.60 ms and a 95th percentile of 42.55 ms. The service used about 0.37% of one CPU and 12.8 MiB of resident memory in that sample. No child processes ran during playback. In one loopback test, switching an active stream to an orientation pattern took 1.7 ms from the HTTP request to the first matching UDP packet. These measurements exclude Wi-Fi, ESP32 LED refresh, and Plex timeline uncertainty. Processing speed depends on the source codec, hardware support, and tone-mapping backend.

## Calibrate the lighting offset with a webcam

Connect a webcam to the Linux laptop near the TV. Close any webcam preview using the device, stop Plex playback, and leave the backlight powered on with Camera capture enabled. The calibration tool uses the same Python, Tkinter, and FFmpeg requirements as the RustRGB webcam app.

From the repository root, run:

```sh
python3 ambilight/offset_calibration.py
```

Select a webcam in the laptop tool and click **Start preview** to check the view. If you connect a camera after launch, click **Refresh cameras**. Open the URL shown by the tool in the Fire TV browser. Point the webcam so the center of the TV and a nearby LED-lit wall patch are both visible. In the laptop preview, click the center of the TV first, then the wall reflection. Click **Run calibration** and keep the camera still until it finishes. The tool sends a short flash sequence and restores the controller to its regular light setting when the test ends.

The tool reports a suggested offset rounded to Cinema Sync's 25 ms increments. Enter it in **Now playing → Offset**. The calibration page uses the same HDMI input and can use the same TV picture mode as Plex. Verify the suggested offset with a movie cut because browser rendering and Plex video playback can have different delays.
