#!/usr/bin/env bash
set -euo pipefail
sudo pacman -S --needed pipewire pipewire-jack ffmpeg libva kscreen networkmanager wpa_supplicant
echo "Run 'sudo modprobe vkms' before starting the app."
echo "Confirm your Wi-Fi adapter supports P2P/Wi-Fi Direct: 'iw list | grep -A10 \"Supported interface modes\"' should list P2P-GO/P2P-client."
cargo build --release
