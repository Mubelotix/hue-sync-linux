# Hue Sync Linux

A Jellyfin server plugin that syncs color-capable Home Assistant lights with video scene colors.

## Jellyfin server plugin

Hue Sync runs on **Jellyfin 12.4 in Linux Docker (amd64 or arm64)**. It works with ordinary Jellyfin clients, including Direct Play. The plugin runs a bundled Rust scene analyzer that decodes the selected local video file with Jellyfin's FFmpeg. The plugin then sends the ranked scene colors to Home Assistant during playback.

1. Pass a Home Assistant long-lived access token into the Jellyfin container as `HA_TOKEN`, or mount it as a secret and set `HA_TOKEN_FILE` to the file path inside the container.
2. In **Dashboard → Plugins → Repositories**, add `https://github.com/Mubelotix/hue-sync-linux/releases/latest/download/hue-sync-manifest.json`. Install **Hue Sync** from the catalog and restart Jellyfin. The URL becomes available when the first GitHub release is published.
3. Open **Hue Sync** in the Jellyfin plugins dashboard. Enable sync, enter the Home Assistant URL as reachable from inside the container, and list the color-capable entities in palette order (for example, `light.left, light.right`). Optionally enter a Jellyfin device ID to limit which playback sessions can use this group of lights. With no device filter, the first eligible session uses the group until it stops or disconnects. Other sessions can take over when they next start playback.

On the first play of a file, analysis runs in the background without delaying the video. Lights hold their current state until the **whole file** has been analyzed. Analysis continues if playback stops; future plays reuse the saved timeline in Jellyfin's cache (`/cache/hue-sync` in the official Docker image). Keep `/cache` on a persistent volume to retain it across container replacements. Pausing and stopping leave the lights at their last color; resuming or seeking uses the current playback position. Any light command already accepted by Home Assistant can still finish as the playback event arrives.

In **Jellyfin Web**, the **Hue Sync** lightbulb next to the audio and subtitle controls lets you turn light sync on or off and choose which configured bulbs follow the current video. Turning sync off or deselecting a bulb leaves it at its last color. Playback changes do not change the server defaults.

Administrators can choose **Calibrate light timing** from the same menu and select a bulb. The built-in test plays a click at each color change and updates just that bulb. Increase the lead if the light is late, or decrease it if the light is early. The 25 ms adjustments preview live; **Save lead** saves the timing for that bulb only. Every bulb uses its own timing during playback on any client. Bulbs without their own calibration use the default lead from the Jellyfin dashboard.

The plugin is intended for local SDR video files. It does not analyze remote streams or Live TV, tone-map HDR, or see anything added on the client. Timing depends on the client reporting its position, pause, and stop to Jellyfin.

For maintainers: pushing a `jellyfin-vX.Y.Z` tag builds the plugin and both Linux analyzers and publishes the ZIP and catalog manifest to GitHub Releases. The **Jellyfin plugin** workflow also produces a ZIP as a build artifact when run manually. For manual installation, extract the ZIP contents into a new folder under `/config/plugins` (for example, `/config/plugins/Hue Sync_0.1.0.0`) and restart Jellyfin. The Jellyfin container user needs to be able to read the files and execute the analyzer.

## Scene detection test data

The [Artemis II scene fixture](tests/fixtures/artemis-ii-scene-cuts.json) identifies the test video, its hard-cut frame indices, and one gradual dissolve. Frame indices start at zero.
