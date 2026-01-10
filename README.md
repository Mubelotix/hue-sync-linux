# Hue Sync Linux

A lightweight Rust application that syncs your Philips Hue lights with your screen on Linux (X11).

## ⚠️ Disclaimer: Vibe-Coded

This project was **vibe-coded**. 

What does that mean? It means the code was written quickly, with a focus on "getting it working" and "making the lights look cool" rather than strictly adhering to every software engineering best practice. You might find some ✨creative✨ solutions in the codebase.

**However**, I use this software personally weekly (for movies, gaming, etc.), so it is actively maintained and stable enough for regular use.

## Features

- **Real-time Screen Capture**: Uses X11 SHM for low-latency screen capture.
- **Vibrancy-First Color Algorithm**: The color extraction logic is tuned to prefer vibrant, interesting colors over dull grays and blacks.
- **Dynamic Transitions**:
  - **Smooth**: For subtle color shifts.
  - **Snappy**: For drastic scene changes or cuts.
- **Multi-Monitor Support**: Choose which monitor to sync with.
- **Stability Bonus**: Keeps the lighting consistent by favoring colors that persist across frames, reducing flicker.

## Prerequisities

- Linux system with X11
- Rust toolchain (`cargo`)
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
   - You can edit this file to tweak the `stability_bonus` or change the target monitor/IP.
