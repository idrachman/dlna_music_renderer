# Fedora/RHEL/openSUSE %postun: $1 is 0 when the package has been removed,
# 1 or more after an upgrade.
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
fi
if [ "$1" -eq 0 ]; then
    # RPM has no "purge": removing the package removes the settings too.
    # The dlna-renderer account is kept, as for other system accounts.
    rm -rf /etc/dlna_music_renderer
    # Folders the package's files were in, which RPM does not track here.
    rmdir /usr/share/dlna-music-renderer /usr/share/doc/dlna-music-renderer \
        /usr/share/licenses/dlna-music-renderer 2>/dev/null || :
else
    systemctl try-restart dlna-music-renderer.service >/dev/null 2>&1 || :
fi
