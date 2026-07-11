# KDE Network Display

Turn an Android tablet into a wireless second monitor for Arch Linux + KDE Plasma (Wayland).

## Architecture

```
┌──────────────────────────────────────────────┐
│           Laptop (Arch + KDE Wayland)         │
│                                               │
│  ┌──────────┐   ┌──────────┐   ┌──────────┐  │
│  │ PipeWire  │──▶│ FFmpeg   │──▶│ TCP      │  │
│  │ xdg-portal│   │ H.264    │   │ Server   │  │
│  │ capture   │   │ encoder  │   │ :8888    │  │
│  └──────────┘   └──────────┘   └────┬─────┘  │
│       │                             │         │
│  ┌────▼─────┐                        │         │
│  │ VKMS     │                        │         │
│  │ virtual  │◀── kscreen-doctor ─────┘         │
│  │ output   │                                  │
│  └──────────┘                                  │
└───────────────────────────────────┬───────────┘
                                    │ TCP (Wi-Fi)
                                    │ H.264 NALs
                                    │
┌───────────────────────────────────▼───────────┐
│           Android Tablet                      │
│                                               │
│  ┌──────────┐   ┌──────────┐   ┌──────────┐  │
│  │ TCP      │──▶│ MediaCodec│──▶│ Surface  │  │
│  │ Client   │   │ Decoder   │   │ Render   │  │
│  └──────────┘   └──────────┘   └──────────┘  │
└──────────────────────────────────────────────-┘
```

## How Virtual Displays Work in KWin

KWin on Wayland supports virtual outputs through **VKMS** (Virtual Kernel Mode Setting):

1. **modprobe vkms** creates a virtual DRM device (`/dev/dri/card1`)
2. KWin detects it as a physical output named `VKMS-1`
3. **kscreen-doctor** enables it, sets a mode (resolution), and positions it
4. Plasma treats it as a real monitor — extend desktop, set scale, etc.

**Limitations:**
- VKMS is a kernel module; must be loaded before KWin starts (or use hot-plug)
- Dummy writes to system memory on every frame (no real encoder)
- Performance matters for capture, not for VKMS itself
- No dynamic `modprobe` without sudo

**Alternative approach:** If you modify KWin, `DrmVirtualOutput` (`src/backends/drm/drm_virtual_output.h`) can be created at runtime via `OutputBackend::createVirtualOutput()`, but currently this is only accessible internally through the screencast plugin. No D-Bus API exists for runtime virtual output creation — you'd need to patch KWin.

## Plasma Quirks Known

| Quirk | Workaround |
|-------|-----------|
| VKMS detected as laptop panel → wrong light sensor behavior | Ignore or mask `iio-sensor-proxy` |
| Scaling artifacts on VKMS output | Set scale to 1 or 2 in Display Settings |
| VKMS refresh rate locked to 60 Hz | Acceptable for capture |

## Setup

### Arch Linux

```bash
chmod +x setup.sh
./setup.sh
```

Or manually:

```bash
sudo pacman -S pipewire pipewire-jack wireplumber xdg-desktop-portal \
    xdg-desktop-portal-kde ffmpeg libva wayland rust cargo kscreen
sudo modprobe vkms
cargo build --release
```

### Android

Open the `android/` directory in Android Studio, build and install on your tablet.

Alternatively, build with Gradle:
```bash
cd android
./gradlew assembleDebug
adb install app/build/outputs/apk/debug/app-debug.apk
```

## Usage

1. Run `./target/release/kde-tablet-monitor`
2. Configure resolution, bitrate, port (default 8888) in the left panel
3. Click **START**
4. A VKMS virtual display will be created and configured
5. A PipeWire capture portal dialog appears — select the **VKMS output** (or the whole screen)
6. Note the server IP shown in the UI
7. On the Android tablet, enter the IP and tap **Connect**

## Low-Latency Encoder Configuration

### Software (libx264): `preset=ultrafast tune=zerolatency profile=baseline` — no B-frames, inline headers.

### VAAPI (h264_vaapi): `rc_mode=CBR async_depth=1` — low-latency rate control, single-frame lookahead.

### NVENC (h264_nvenc): `preset=llhp tune=ull rc=cbr b_ref_mode=0` — low-latency high-performance, no B-frames.

GOP = framerate (1-second interval). Short GOP avoids long decoder recovery after packet loss.

## Testing on KDE Plasma Wayland

1. **Before running**: load VKMS (`sudo modprobe vkms`) and verify with `lsmod | grep vkms`
2. **Check PipeWire**: `pw-cli list-objects | grep -i node`
3. **Test capture**: run `kde-tablet-monitor`, click START — the portal dialog appears
4. **Monitor encoder**: check `target/release/kde-tablet-monitor` logs for encoder name and frame stats
5. **Network test**: `nc -v <tablet-ip> 8888` to verify connectivity
6. **Check latency**: display a timer on the Linux desktop and photograph both screens

## Latency Expectations

| Segment | Latency |
|---------|---------|
| PipeWire capture | 1–2 frames (DMA-BUF) |
| BGRZ → YUV420P | ~1 ms |
| H.264 encode (ultrafast) | 3–8 ms |
| TCP transport | 1–5 ms (local Wi-Fi) |
| MediaCodec decode | 1–3 frames |
| **Total end-to-end** | **50–150 ms** typical |

**Factors that increase latency:**
- Wi-Fi congestion (packet loss → decoder waits for next keyframe)
- Software encoding (use VAAPI/NVENC if available)
- Large resolutions (1440p+)
- V-Sync on tablet display

## Project Structure

```
├── Cargo.toml
├── setup.sh
├── src/
│   ├── main.rs           # GUI entry point
│   ├── app.rs            # egui application
│   ├── capture.rs        # PipeWire screen capture
│   ├── encoder.rs        # FFmpeg H.264 encoding
│   ├── transport.rs      # TCP streaming
│   ├── config.rs         # Settings
│   └── virtual_display.rs # VKMS setup
├── android/
│   ├── app/
│   │   └── src/main/
│   │       ├── AndroidManifest.xml
│   │       ├── res/layout/activity_main.xml
│   │       └── java/com/example/wifidisplay/
│   │           ├── MainActivity.kt
│   │           └── TcpReceiver.kt
│   ├── build.gradle.kts
│   └── settings.gradle.kts
└── README.md
```

## Wire Protocol

| Offset | Size | Type | Description |
|--------|------|------|-------------|
| 0      | 4    | u32 LE | Total packet length (data + 9) |
| 4      | 8    | u64 LE | Presentation timestamp (µs) |
| 12     | 1    | u8     | Keyframe flag (0/1) |
| 13     | N    | bytes  | Raw H.264 NAL unit data |

## License

MIT
