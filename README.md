# HomeAssistant Lights for Jellyfin

Bring the colors from your movies into the room. HomeAssistant Lights changes your Home Assistant lights with the scene, right from Jellyfin.

![The HomeAssistant Lights menu open next to the Jellyfin player controls](screenshots/player.webp)

## Install HomeAssistant Lights

You’ll need **Jellyfin 12.4 in Docker on Linux** and at least one color-capable light in **Home Assistant**.

1. In Jellyfin, open **Dashboard → Plugins → Repositories**. Add a repository called **HomeAssistant Lights** with this URL:
   ```text
   https://github.com/Mubelotix/hue-sync-linux/releases/latest/download/homeassistant-lights-manifest.json
   ```
2. Open the **Catalog**, install **HomeAssistant Lights**, and restart Jellyfin.

**Prefer to install manually?** Download the plugin ZIP from the [latest release](https://github.com/Mubelotix/hue-sync-linux/releases/latest), extract it into its own folder under `/config/plugins`, then restart Jellyfin.

## Connect your lights

1. In your Home Assistant profile, create a **long-lived access token**.
2. In Jellyfin, open **Dashboard → Plugins → HomeAssistant Lights**. Enable lighting sync, enter your Home Assistant URL, paste the token, and list the lights you want to use (for example, `light.living_room`). Select **Save**.
3. Play a video from your library. In **Jellyfin Web**, the lightbulb next to the audio and subtitle controls lets you turn sync on or off and choose which lights follow the video.

![HomeAssistant Lights settings in the Jellyfin dashboard](screenshots/settings.webp)

The first time you play a movie, the plugin analyzes it in the background. The movie starts immediately; the lights join in when analysis finishes. Later plays reuse the saved result.
