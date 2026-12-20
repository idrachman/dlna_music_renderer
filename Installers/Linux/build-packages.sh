#!/usr/bin/env bash
#
# Builds the Linux packages: a .deb (Debian, Ubuntu, Raspberry Pi OS) and an
# .rpm (Fedora, RHEL/Rocky/Alma, openSUSE) for each processor asked for.
#
# Usage: Installers/Linux/build-packages.sh [amd64] [arm64]
#   With no argument, builds for this machine's processor. arm64 can be
#   cross-built on an amd64 machine with the setup in .cargo/config.toml
#   (aarch64-linux-gnu-gcc and the arm64 libasound2-dev).
#
# Writes, for example:
#   Installers/Linux/OutputARM64/dlna-music-renderer_0.5.1-1_arm64.deb
#   Installers/Linux/OutputARM64/dlna-music-renderer-0.5.1-1.aarch64.rpm
#
# Needs: cargo install cargo-deb cargo-generate-rpm

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_DIR="$(cd "$SCRIPT_DIR/../.." && pwd)"

die() { echo "Error: $*" >&2; exit 1; }

[[ "$(uname -s)" == "Linux" ]] || die "build the Linux packages on Linux (WSL works)."
cargo deb --version >/dev/null 2>&1 || die "cargo-deb is missing: cargo install cargo-deb"
cargo generate-rpm --version >/dev/null 2>&1 || die "cargo-generate-rpm is missing: cargo install cargo-generate-rpm"

archs=("$@")
if [[ ${#archs[@]} -eq 0 ]]; then
    case "$(uname -m)" in
        x86_64)  archs=(amd64) ;;
        aarch64) archs=(arm64) ;;
        *) die "no package target for $(uname -m); pass amd64 or arm64." ;;
    esac
fi

cd "$REPO_DIR"
for arch in "${archs[@]}"; do
    case "$arch" in
        amd64) triple=x86_64-unknown-linux-gnu;  output_dir="$SCRIPT_DIR/OutputAMD64" ;;
        arm64) triple=aarch64-unknown-linux-gnu; output_dir="$SCRIPT_DIR/OutputARM64" ;;
        *) die "unknown processor '$arch' (use amd64 or arm64)." ;;
    esac
    echo "=== $arch ($triple)"
    mkdir -p "$output_dir"

    # Stripped: cargo-generate-rpm packages the binary as it finds it.
    CARGO_PROFILE_RELEASE_STRIP=symbols cargo build --release --locked --target "$triple"
    cargo deb --no-build --no-strip --target "$triple" --output "$output_dir/"
    cargo generate-rpm --target "$triple" --output "$output_dir/"
done

echo
echo "Packages:"
for arch in "${archs[@]}"; do
    case "$arch" in
        amd64) ls -1 "$SCRIPT_DIR/OutputAMD64/"*.deb "$SCRIPT_DIR/OutputAMD64/"*.rpm ;;
        arm64) ls -1 "$SCRIPT_DIR/OutputARM64/"*.deb "$SCRIPT_DIR/OutputARM64/"*.rpm ;;
    esac
done
