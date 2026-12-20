# Fedora/RHEL/openSUSE %post: $1 is 1 on a new installation, 2 or more on
# an upgrade (the old version's %postun then restarts the renderer).
sh /usr/share/dlna-music-renderer/configure.sh

if [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || :
fi
if [ "$1" -eq 1 ]; then
    # Unlike most Fedora packages, start the renderer straight away and at
    # every boot: it is a daemon with nothing to set up first.
    systemctl enable dlna-music-renderer.service >/dev/null 2>&1 || :
    if [ -d /run/systemd/system ]; then
        systemctl start dlna-music-renderer.service >/dev/null 2>&1 || :
    fi
fi
