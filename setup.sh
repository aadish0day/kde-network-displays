#!/usr/bin/env bash
set -euo pipefail

echo "=== KDE Network Display — Arch Linux Setup ==="

# 1. Install system dependencies
echo ">>> Installing system packages..."
sudo pacman -S --needed --noconfirm \
    pipewire \
    pipewire-jack \
    wireplumber \
    xdg-desktop-portal \
    xdg-desktop-portal-kde \
    ffmpeg \
    libva \
    libva-utils \
    wayland \
    rust \
    cargo \
    kscreen

# 2. Ensure services are running
echo ">>> Ensuring PipeWire + WirePlumber are running..."
systemctl --user enable --now pipewire.socket 2>/dev/null || true
systemctl --user enable --now pipewire-pulse.socket 2>/dev/null || true
systemctl --user enable --now wireplumber 2>/dev/null || true

# 3. Verify VKMS support
echo ">>> Checking VKMS (Virtual Kernel Mode Setting)..."
if ! lsmod | grep -q vkms; then
    echo "VKMS module not loaded."
    echo "Either:"
    echo "  a) Load it now:  sudo modprobe vkms"
    echo "  b) Add to /etc/modules-load.d/vkms.conf for persistence"
    echo ""
    read -rp "Load VKMS now with sudo? [Y/n]: " answer
    case "${answer:-Y}" in
        [Yy]* ) sudo modprobe vkms && echo "VKMS loaded." ;;
        * ) echo "Skipping VKMS load. Run: sudo modprobe vkms" ;;
    esac
else
    echo "VKMS already loaded."
fi

# 4. Build the Rust project
echo ">>> Building kdisplay..."
cargo build --release

echo ""
echo "=== Setup complete ==="
echo ""
echo "To run:  ./target/release/kde-tablet-monitor"
echo ""
echo "Start the app, configure settings, and click START."
echo "On your Android device, open the Wifi Display app and"
echo "enter the IP shown in the UI."
echo ""
echo "First-time PipeWire capture will prompt for screen selection"
echo "via the KDE portal dialog."
