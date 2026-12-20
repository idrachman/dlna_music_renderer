#!/bin/sh
#
# Run by the .deb and .rpm install scripts, as root, on every install and
# upgrade: creates the dlna-renderer system account and, on a new
# installation, the settings file /etc/dlna_music_renderer/renderer.toml.
# An existing settings file is never touched, so upgrades keep the
# renderer's name, UUID and audio settings.

set -e

ACCOUNT=dlna-renderer
CONFIG_DIR=/etc/dlna_music_renderer
CONFIG_FILE="$CONFIG_DIR/renderer.toml"
TEMPLATE=/usr/share/dlna-music-renderer/renderer.toml
SYSUSERS_FILE=/usr/lib/sysusers.d/dlna-music-renderer.conf

if ! getent passwd "$ACCOUNT" >/dev/null; then
    if command -v systemd-sysusers >/dev/null 2>&1; then
        systemd-sysusers "$SYSUSERS_FILE"
    else
        useradd --system --user-group --no-create-home --home-dir /nonexistent \
            --shell /usr/sbin/nologin --comment "DLNA Music Renderer" "$ACCOUNT"
    fi
fi

# The renderer saves its settings here (renames, the settings page), so the
# folder and file belong to the service account.
install -d -m 755 -o "$ACCOUNT" -g "$ACCOUNT" "$CONFIG_DIR"
if [ ! -e "$CONFIG_FILE" ]; then
    install -m 644 -o "$ACCOUNT" -g "$ACCOUNT" "$TEMPLATE" "$CONFIG_FILE"
fi
