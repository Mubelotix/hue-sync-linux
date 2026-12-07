# Hue Sync Linux

A lightweight Rust application that syncs your Philips Hue lights with your screen on Linux (X11).

## ⚠️ Disclaimer: Vibe-Coded

This project was **vibe-coded**. 

What does that mean? It means the code was written quickly, with a focus on "getting it working" and "making the lights look cool" rather than strictly adhering to every software engineering best practice. You might find some ✨creative✨ solutions in the codebase.

**However**, I use this software personally weekly (for movies, gaming, etc.), so it is actively maintained and stable enough for regular use.

## Features

- **Real-time Screen Capture**: Uses X11 SHM for low-latency screen capture.
- **Ranked Color Palette**: Wu quantization in OKLab extracts representative colors. Ranking favors vivid colors with meaningful screen coverage and avoids putting several near-identical shades first.
- **Scene-Synced Lighting**: Checks the screen for hard cuts about every 150 ms, selects a new palette on the first frame and at each detected cut, and holds the colors between cuts.
- **Multi-Monitor Support**: Choose which monitor to sync with.

## Prerequisities

- Linux system with X11 and the XCB development library (`libxcb1-dev` on Debian/Ubuntu)
- Rust 1.90 or later (`cargo`)
- Philips Hue Bridge and Lights

## Installation & Usage

1. **Clone the repository:**
   ```bash
   git clone https://github.com/Mubelotix/hue-sync-linux.git
   cd hue-sync-linux
   ```

2. **Run with Cargo:**
   ```bash
   cargo run --release
   ```

3. **First Run Setup:**
   - The app will detect your monitors. Select the one you want to capture.
   - It will ask for your Hue Bridge IP.
   - Value prompt: Press the physical button on your Hue Bridge to pair.

4. **Configuration:**
    - Settings are saved to `config.json` in the run directory.
   - You can edit this file to change the target monitor or bridge IP.

## Scene detection test data

The [Artemis II scene fixture](tests/fixtures/artemis-ii-scene-cuts.json) identifies the test video, its hard-cut frame indices, and one gradual dissolve. Frame indices start at zero.
