# Hue Sync Linux

A lightweight Rust application that syncs color-capable Home Assistant lights with your screen on Linux (X11).

## Jellyfin server plugin

Hue Sync also runs on **Jellyfin 12.4 in Linux Docker (amd64 or arm64)**. It works with ordinary Jellyfin clients, including Direct Play. The server decodes the selected local video file with Jellyfin's FFmpeg and sends the ranked scene colors to Home Assistant.

1. Pass a Home Assistant long-lived access token into the Jellyfin container as `HA_TOKEN`, or mount it as a secret and set `HA_TOKEN_FILE` to the file path inside the container.
2. In **Dashboard → Plugins → Repositories**, add `https://github.com/Mubelotix/hue-sync-linux/releases/latest/download/hue-sync-manifest.json`. Install **Hue Sync** from the catalog and restart Jellyfin. The URL becomes available when the first GitHub release is published.
3. Open **Hue Sync** in the Jellyfin plugins dashboard. Enable sync, enter the Home Assistant URL as reachable from inside the container, and list the color-capable entities in palette order (for example, `light.left, light.right`). Optionally enter a Jellyfin device ID to limit which playback sessions can use this group of lights. With no device filter, the first eligible session uses the group until it stops or disconnects. Other sessions can take over when they next start playback.

On the first play of a file, analysis runs in the background without delaying the video. Lights hold their current state until the **whole file** has been analyzed. Analysis continues if playback stops; future plays reuse the saved timeline in Jellyfin's cache (`/cache/hue-sync` in the official Docker image). Keep `/cache` on a persistent volume to retain it across container replacements. Pausing and stopping leave the lights at their last color; resuming or seeking uses the current playback position. Any light command already accepted by Home Assistant can still finish as the playback event arrives.

The plugin is intended for local SDR video files. It does not analyze remote streams or Live TV, tone-map HDR, or see anything added on the client. Timing depends on the client reporting its position, pause, and stop to Jellyfin.

For maintainers: pushing a `jellyfin-vX.Y.Z` tag builds the plugin and both Linux analyzers and publishes the ZIP and catalog manifest to GitHub Releases. The **Jellyfin plugin** workflow also produces a ZIP as a build artifact when run manually. For manual installation, extract the ZIP contents into a new folder under `/config/plugins` (for example, `/config/plugins/Hue Sync_0.1.0.0`) and restart Jellyfin. The Jellyfin container user needs to be able to read the files and execute the analyzer.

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
