#!/usr/bin/env bash
set -euo pipefail
cd -- "$(dirname -- "$0")"
android_jar=${ANDROID_JAR:-/usr/lib/android-sdk/platforms/android-23/android.jar}
build_tools=${ANDROID_BUILD_TOOLS:-/opt/cinema-android-build-tools/android-15}
output=$(realpath -m -- "${1:-Cinema-Sync-Timing.apk}")
key_dir=${XDG_DATA_HOME:-"$HOME/.local/share"}/cinema-sync-fire-tv
umask 077
mkdir -p "$key_dir"
key="$key_dir/debug.p12"
if [[ ! -f "$key" ]]; then
    keytool -genkeypair -keystore "$key" -storetype PKCS12 -storepass android \
        -keypass android -alias cinema-sync -keyalg RSA -keysize 2048 -validity 3650 \
        -dname 'CN=Cinema Sync Development'
fi
work=$(mktemp -d)
trap 'find "$work" -depth -delete' EXIT
mkdir "$work/classes" "$work/dex"
javac --release 8 -classpath "$android_jar" -d "$work/classes" src/org/rustrgb/cinemasync/*.java
"$build_tools/d8" --min-api 23 --lib "$android_jar" --output "$work/dex" "$work"/classes/org/rustrgb/cinemasync/*.class
"$build_tools/aapt" package -f -M AndroidManifest.xml -I "$android_jar" -F "$work/unsigned.apk"
(cd "$work/dex" && "$build_tools/aapt" add "$work/unsigned.apk" classes.dex)
"$build_tools/zipalign" -f 4 "$work/unsigned.apk" "$work/aligned.apk"
"$build_tools/apksigner" sign --ks "$key" --ks-pass pass:android --ks-key-alias cinema-sync --out "$output" "$work/aligned.apk"
"$build_tools/apksigner" verify --verbose "$output"
