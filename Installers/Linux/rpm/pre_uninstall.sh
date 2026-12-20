# Fedora/RHEL/openSUSE %preun: $1 is 0 when the package is being removed,
# 1 or more when this version is being replaced by an upgrade.
if [ "$1" -eq 0 ]; then
    systemctl disable --now dlna-music-renderer.service >/dev/null 2>&1 || :
fi
