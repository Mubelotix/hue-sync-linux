use std::io::{self, BufRead, BufReader};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

#[path = "../palette.rs"]
mod palette;
#[path = "../scene.rs"]
mod scene;

const MAX_EDGE: usize = 320;
// Matches FFmpeg's 20/3 frames per second below, in Jellyfin's 100 ns units.
const SAMPLE_TICKS: u64 = 1_500_000;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Scene {
    position_ticks: u64,
    colors: Vec<[u8; 3]>,
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let [ffmpeg, file, stream_index] = args.as_slice() else {
        anyhow::bail!("Usage: hue-scene-analyzer FFMPEG MEDIA_FILE VIDEO_STREAM_INDEX");
    };
    let stream_index: u32 = stream_index
        .to_str()
        .context("Invalid video stream index")?
        .parse()?;
    let filter = format!(
        "fps=20/3:start_time=0:round=up,scale={MAX_EDGE}:{MAX_EDGE}:force_original_aspect_ratio=decrease"
    );
    let mut ffmpeg = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-xerror"])
        .args([
            "-protocol_whitelist",
            "file,pipe",
            "-threads",
            "2",
            "-filter_threads",
            "1",
            "-i",
        ])
        .arg(file)
        .args(["-map", &format!("0:{stream_index}"), "-vf", &filter])
        .args(["-threads", "1", "-c:v", "ppm", "-f", "image2pipe", "pipe:1"])
        .stdout(Stdio::piped())
        .spawn()
        .context("Could not start FFmpeg")?;

    let frames = BufReader::new(ffmpeg.stdout.take().unwrap());
    let timeline = analyze(frames);
    if timeline.is_err() {
        let _ = ffmpeg.kill();
    }
    let status = ffmpeg.wait()?;
    let timeline = timeline?;
    ensure!(status.success(), "FFmpeg failed: {status}");
    ensure!(
        !timeline.is_empty(),
        "FFmpeg produced no usable video frames"
    );
    serde_json::to_writer(io::stdout().lock(), &timeline)?;
    Ok(())
}

fn analyze(mut frames: impl BufRead) -> Result<Vec<Scene>> {
    let mut detector = scene::SceneDetector::default();
    let mut timeline = Vec::new();
    let mut header = String::new();
    let mut rgb = Vec::new();
    let mut bgra = Vec::new();
    let mut position_ticks = 0;

    // FFmpeg emits a P6 header before each frame, preserving its aspect ratio
    // without adding letterbox pixels for the analyzer to count as colors.
    loop {
        header.clear();
        if frames.read_line(&mut header)? == 0 {
            break;
        }
        ensure!(
            header.trim_end() == "P6",
            "Expected a PPM frame from FFmpeg"
        );
        header.clear();
        frames.read_line(&mut header)?;
        let mut dimensions = header.split_whitespace();
        let width: usize = dimensions.next().context("Missing frame width")?.parse()?;
        let height: usize = dimensions.next().context("Missing frame height")?.parse()?;
        ensure!(
            (1..=MAX_EDGE).contains(&width) && (1..=MAX_EDGE).contains(&height),
            "Invalid frame dimensions"
        );
        header.clear();
        frames.read_line(&mut header)?;
        ensure!(header.trim_end() == "255", "Expected 8-bit RGB from FFmpeg");

        rgb.resize(width * height * 3, 0);
        frames.read_exact(&mut rgb)?;
        bgra.resize(width * height * 4, 0);
        for (src, dst) in rgb.chunks_exact(3).zip(bgra.chunks_exact_mut(4)) {
            dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
        }
        if detector.update(&bgra, width, height).is_some() {
            let colors: Vec<_> = palette::extract_palette(&bgra, width, height)
                .into_iter()
                .map(|color| [color.r, color.g, color.b])
                .collect();
            if !colors.is_empty() {
                timeline.push(Scene {
                    position_ticks,
                    colors,
                });
            }
        }
        position_ticks += SAMPLE_TICKS;
    }

    Ok(timeline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_follow_frames_including_frames_without_cuts() {
        let mut frames = Vec::new();
        for rgb in [[255, 0, 0], [255, 0, 0], [0, 0, 255]] {
            frames.extend(b"P6\n2 1\n255\n");
            frames.extend(rgb.repeat(2));
        }

        let timeline = analyze(frames.as_slice()).unwrap();
        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline[0].position_ticks, 0);
        assert_eq!(timeline[0].colors, [[255, 0, 0]]);
        assert_eq!(timeline[1].position_ticks, 3_000_000);
        assert_eq!(timeline[1].colors, [[0, 0, 255]]);
    }
}
