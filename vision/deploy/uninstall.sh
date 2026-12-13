#!/usr/bin/env bash
set -euo pipefail

if (( EUID != 0 )) || (( $# != 0 )); then
    printf 'Usage as root: %s\n' "$0" >&2
    exit 2
fi
service=rustrgb-vision.service
if systemctl is-active --quiet "$service" || systemctl is-enabled --quiet "$service"; then
    printf 'Stop and disable %s before removing the installed files.\n' "$service" >&2
    exit 1
fi
rm -f -- /usr/local/bin/rustrgb-vision /usr/local/bin/rustrgb-vision.previous \
    "/etc/systemd/system/$service" "/etc/systemd/system/$service.previous"
systemctl daemon-reload
printf 'Configuration and profiles remain in /etc/rustrgb-vision and /var/lib/rustrgb-vision.\n'
