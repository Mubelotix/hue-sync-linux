# Hue Sync Linux

A lightweight Rust application that syncs color-capable Home Assistant lights with your screen on Linux (X11).

## ⚠️ Disclaimer: Vibe-Coded

This project was **vibe-coded**. 

What does that mean? It means the code was written quickly, with a focus on "getting it working" and "making the lights look cool" rather than strictly adhering to every software engineering best practice. You might find some ✨creative✨ solutions in the codebase.

**However**, I use this software personally weekly (for movies, gaming, etc.), so it is actively maintained and stable enough for regular use.

## Features

- **Real-time Screen Capture**: Uses X11 SHM for low-latency screen capture.
- **Ranked Color Palette**: Wu quantization in OKLab extracts representative colors. Ranking favors vivid colors with meaningful screen coverage and avoids putting several near-identical shades first.
- **Scene-Synced Lighting**: Checks the screen for hard cuts about every 150 ms, selects a new palette on the first frame and at each detected cut, and holds the colors between cuts.
- **Multi-Monitor Support**: Choose which monitor to sync with.

## Prerequisites

- Linux system with X11 and the XCB development library (`libxcb1-dev` on Debian/Ubuntu)
- Rust 1.90 or later (`cargo`)
- A reachable Home Assistant instance with at least one color-capable `light` entity

## Installation & Usage

1. **Clone the repository:**
   ```bash
   git clone https://github.com/Mubelotix/hue-sync-linux.git
   cd hue-sync-linux
   ```

2. **Create a long-lived access token** in your Home Assistant profile under **Security**. Set it as `HA_TOKEN` when running the app. In Bash:
   ```bash
   read -rs -p 'Home Assistant access token: ' HA_TOKEN; echo
   HA_TOKEN="$HA_TOKEN" cargo run --release
   unset HA_TOKEN
   ```

3. **First Run Setup:**
   - The app will detect your monitors. Select the one you want to capture.
   - Enter your Home Assistant base URL, such as `https://home-assistant.example.com` or `http://homeassistant.local:8123`.
   - Choose from the listed color-capable lights by entering their entity IDs, separated by commas. The order assigns palette colors to lights, starting with the highest-ranked color.

4. **Configuration:**
   - Edit `home_assistant_url`, `light_entities`, or `monitor_index` in `config.json` in the run directory to change your setup.
   - If you used the direct Hue Bridge integration, your monitor selection is retained and the app prompts for the new Home Assistant settings.

## Scene detection test data

The [Artemis II scene fixture](tests/fixtures/artemis-ii-scene-cuts.json) identifies the test video, its hard-cut frame indices, and one gradual dissolve. Frame indices start at zero.
