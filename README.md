# KDE Second Screen

Turn a **Samsung tablet** (via its built-in **Smart View** Miracast receiver) into an
**extended** KDE Plasma monitor over Wi-Fi Direct — no APK to install on the tablet.

This is a spec-compliant Wi-Fi Display (WFD / Miracast) **source** for Linux. Samsung's
Smart View speaks stock WFD, so a correct RTSP M1–M5 source plus a VKMS virtual output
is all that's needed: the tablet's Smart View discovers the laptop, you tap to connect
(PBC), and the tablet becomes a usable extended desktop you can drag windows onto — right
beside your real display.

> **Extend, not mirror.** By default the VKMS output is placed to the *right* of the
> primary display (`extend_position` in `Config`). To mirror the laptop screen instead,
> set `capture_target = PhysicalDisplay` — but that removes the VKMS / `kscreen-doctor`
> steps entirely.

## UI

Modeled after GNOME Network Displays, with four pages:

- **No Wi-Fi P2P Adapter Found**: shown when no WFD-capable adapter is discovered.
- **Available Video Sinks**: discovered devices (your tablet); click to connect.
- **Connecting / Streaming**: connection progress (each RTSP M-step by name) and live
  stats (fps, bitrate, latency).
- **Error**: error message with a Return button.

## Architecture

```
┌─────────────────────────────────────────────┐
│               Linux Machine                  │
│                                              │
│  ┌──────────┐   ┌───────────┐   ┌─────────┐ │
│  │ PipeWire  │──▶│  FFmpeg   │──▶│  RTP/UDP │ │
│  │ xdg-portal │   │  H.264    │   │  stream  │ │
│  │  capture   │   │  encoder  │   │          │ │
│  └──────────┘   └───────────┘   └────┬─────┘ │
│       │                               │        │
│  ┌────▼─────┐                         │        │
│  │ VKMS     │◀── kscreen-doctor ───────┘        │
│  │ virtual  │ (extend position)                │
│  │ output   │                                  │
│  └──────────┘                                  │
│       │                                        │
│  ┌────▼─────┐   ┌───────────┐                  │
│  │ P2P via   │──▶│   WFD     │                  │
│  │ NetworkM. │   │  RTSP M1-M5│                 │
│  │ + wpa_sup  │   │  + stream  │                │
│  │  vendor IE │   │           │                 │
│  └──────────┘  └───────────┘                   │
└───────────────────────────────┬────────────────┘
                                  │ Wi-Fi P2P + WFD (RTP/UDP)
                                  ▼
┌─────────────────────────────────────────────┐
│   Samsung tablet (Smart View / stock Miracast) │
│   discovered as a sink, connects via PBC.      │
└─────────────────────────────────────────────┘
```

WFD has two phases: (1) P2P connection via NetworkManager + `wpa_supplicant` vendor IE
injection, then (2) WFD RTSP M1–M5 negotiation, then (3) RTP/UDP H.264 streaming.

## Setup

```bash
chmod +x setup.sh && ./setup.sh
```

Or manually:

```bash
sudo pacman -S pipewire pipewire-jack ffmpeg libva kscreen networkmanager wpa_supplicant
sudo modprobe vkms          # required for the virtual output
```

### Prerequisites (verify before suspecting code bugs)

1. `iw list` shows P2P support on your Wi-Fi adapter (not all do — this fails silently
   as "device never appears in Smart View").
2. `sudo modprobe vkms && lsmod | grep vkms` — virtual output kernel module present.

## Usage

1. `sudo modprobe vkms`
2. `./target/release/kde-second-screen`
3. Click **Scan**.
4. On the Samsung tablet: swipe down → **Smart View** → it should list your laptop.
5. Tap the laptop in Smart View (PBC / push-button pairing — no PIN entry).
6. The VKMS output appears in KDE Display Settings, positioned beside your primary
   display; drag windows onto it.

## Samsung-specific correctness (why this variant exists)

Samsung Smart View is a *certified* Miracast client and is picky. These are the gaps
that, if cut, make the tablet either never list the source or silently freeze:

- **WFD IE in P2P probe responses** (`src/wfd_ie.rs` + `src/p2p.rs`). The WFD Device
  Information IE must be present in P2P probe responses/beacons. We set it both via the
  NetworkManager `wfd-ies` connection setting **and** directly through the
  `wpa_supplicant` control socket (`P2P_SET vendor_elem`) for probe-response (type 2)
  and beacon (type 0) frames — the part NetworkManager does not expose over D-Bus.
  `wfd_ie.rs` builds the exact 802.11 vendor IE (`0xDD | len | OUI 50:6F:9A | type 0x0A |
  subelements`) and has a byte-exact unit test against a hand-worked fixture.
- **Conservative, known-compatible video formats** (`src/wfd/params.rs`). We advertise
  H.264 Constrained Baseline Profile, level 3.1/3.2, CEA 1280x720p30 and 1920x1080p30,
  biased toward 1080p30. We send an explicit `wfd_audio_codecs: none` (a missing audio
  line makes some sinks treat the message as malformed), `wfd_uibc_capability:
  input_category=none` (touch/pen back-channel is out of scope), and
  `wfd_content_protection: none`.
- **RTP timestamp continuity** (`src/wfd/stream.rs`). The 90 kHz RTP clock is derived
  from a strictly-monotonic frame counter advancing at the negotiated framerate, *not*
  from wall-clock or per-frame PTS deltas that can jump on a dropped frame — a
  discontinuous clock is a known Samsung freeze trigger.
- **M4 format validation** (`src/wfd/rtsp.rs`). A `SET_PARAMETER` that imposes a
  `wfd_video_formats` value we never advertised is rejected (RTSP 461). The M1–M5
  request ordering is enforced by a state machine; out-of-order sink requests are
  rejected so a broken client is diagnosable instead of stalling silently.

## Where this diverges from the reference repos

The WFD/Miracast source logic follows **GNOME Network Displays** (`gnome-network-displays`),
the shipped, tested implementation, for P2P IE handling, capability negotiation, and RTP
payloading. Where a from-scratch choice and that reference disagreed, the reference's
proven-against-real-hardware behavior was preferred (noted in code comments). The KWin
virtual-output path is realized here via `kscreen-doctor` (VKMS) rather than a direct
KWin D-Bus call, which is the practical, supported mechanism on KDE Plasma 6.

## Manual verification checklist

1. `iw list` shows P2P support (P2P-GO / P2P-client) — else it fails as "never appears".
2. `sudo modprobe vkms && lsmod | grep vkms`.
3. Launch the app; confirm the VKMS output appears in KDE Display Settings *before*
   opening Smart View.
4. On the tablet: Smart View → confirm the laptop's hostname is listed.
5. If not listed: check IE injection actually happened (the exact bytes sent via the
   `wpa_supplicant` control socket are logged) before suspecting RTSP.
6. Listed but pairing fails: check PBC vs PIN expectations on the Smart View prompt.
7. Connects but picture never starts: check RTSP logs for the M-step it stalled at.
8. Streams but freezes after a few seconds: check RTP PTS continuity in
   `src/wfd/stream.rs` logs first — matches the known Samsung freeze pattern.

## Tests

```bash
cargo test
```

Covers: byte-exact WFD vendor IE construction, WFD param bitmask (de)serialization,
RTSP M1–M5 out-of-order rejection, and RTP FU-A fragmentation boundaries.

## License

MIT
