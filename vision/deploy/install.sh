#!/usr/bin/env bash
set -euo pipefail

if (( EUID != 0 )) || (( $# != 1 )); then
    printf 'Usage as root: %s /path/to/release/rustrgb-vision\n' "$0" >&2
    exit 2
fi
binary=$1
if [[ ! -f "$binary" || ! -x "$binary" ]]; then
    printf 'The release binary is missing or not executable.\n' >&2
    exit 2
fi
assets=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
service=rustrgb-vision
target="/usr/local/bin/$service"
config="/etc/$service/config.json"
unit="/etc/systemd/system/$service.service"

if ! getent group video >/dev/null; then
    printf 'The system video group is required.\n' >&2
    exit 1
fi
if ! getent passwd "$service" >/dev/null; then
    useradd --system --user-group --no-create-home --home-dir "/var/lib/$service" \
        --shell /usr/sbin/nologin "$service"
fi
install -d -o root -g "$service" -m 0750 "/etc/$service"
if [[ ! -e "$config" ]]; then
    install -o root -g "$service" -m 0640 "$assets/config.json" "$config"
fi
install -d -m 0755 /usr/local/bin
temporary=$(mktemp "/usr/local/bin/.$service.XXXXXX")
trap 'rm -f -- "$temporary"' EXIT
install -o root -g root -m 0755 "$binary" "$temporary"
if [[ -f "$target" ]]; then
    install -o root -g root -m 0755 "$target" "$target.previous"
fi
if [[ -f "$unit" ]]; then
    install -o root -g root -m 0644 "$unit" "$unit.previous"
fi
mv -f -- "$temporary" "$target"
install -o root -g root -m 0644 "$assets/$service.service" "$unit"
printf 'Installed Vision files. Review %s, then reload systemd before starting or restarting the service.\n' "$config"
