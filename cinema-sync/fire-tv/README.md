# Cinema Sync Timing for Fire TV

This Android companion reads the Plex media session on Fire OS. It sends the estimated position to Cinema Sync while Plex is playing. Cinema Sync accepts small corrections only from the IP of the Fire TV selected in Plex, for the current movie. Plex still handles movie selection, pause, and seeks. The existing manual offset still applies.

Build with JDK, Android platform 23 or later, and Android Build Tools 35. Set `ANDROID_JAR` and `ANDROID_BUILD_TOOLS` if they are installed outside the default paths in `build.sh`.

```sh
bash build.sh /tmp/Cinema-Sync-Timing.apk
```

Enable ADB Debugging on the Cube and approve its pairing prompt. Replace `FIRE_TV_IP` with the Cube's LAN address.

```sh
adb connect FIRE_TV_IP:5555
adb -s FIRE_TV_IP:5555 install -r /tmp/Cinema-Sync-Timing.apk
adb -s FIRE_TV_IP:5555 shell am start -n org.rustrgb.cinemasync/.MainActivity
```

Enter the Cinema Sync server URL in the companion and save it. Grant notification access in the companion's settings button. If Fire OS hides that screen, use ADB while authorized.

```sh
adb -s FIRE_TV_IP:5555 shell cmd notification allow_listener org.rustrgb.cinemasync/.PlexTimingService
```

Start a movie in Plex with the Fire TV selected in Cinema Sync. Look for **Fire TV timing** in Now Playing. If it doesn't appear, check whether Plex publishes a current position on the Cube with `adb shell dumpsys media_session`. The presence and cadence of Plex media-session metadata can vary by app version.
