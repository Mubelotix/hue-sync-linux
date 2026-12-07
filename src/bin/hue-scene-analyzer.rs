use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader};
use std::process::{ChildStdout, Command, Stdio};

use anyhow::{Context, Result, ensure};
use serde::Serialize;

#[path = "../palette.rs"]
mod palette;
#[path = "../scene.rs"]
mod scene;

const MAX_EDGE: usize = 320;
// Matches FFmpeg's 20/3 frames per second below, in Jellyfin's 100 ns units.
const SAMPLE_TICKS: u64 = 1_500_000;
const TARGET_SCENE_TICKS: u64 = 40_000_000;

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
    // Keep only scores in memory on the first pass, then extract palettes for
    // the selected frames on the second pass.
    let scores = with_frames(ffmpeg, file, stream_index, score_frames)?;
    ensure!(!scores.is_empty(), "FFmpeg produced no usable video frames");
    let selected = select_scenes(&scores);
    let timeline = with_frames(ffmpeg, file, stream_index, |frames| {
        extract_scenes(frames, &selected)
    })?;
    serde_json::to_writer(io::stdout().lock(), &timeline)?;
    Ok(())
}

fn with_frames<T>(
    ffmpeg: &OsStr,
    file: &OsStr,
    stream_index: u32,
    read: impl FnOnce(BufReader<ChildStdout>) -> Result<T>,
) -> Result<T> {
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
    let result = read(frames);
    if result.is_err() {
        let _ = ffmpeg.kill();
    }
    let status = ffmpeg.wait()?;
    let result = result?;
    ensure!(status.success(), "FFmpeg failed: {status}");
    Ok(result)
}

fn score_frames(frames: impl BufRead) -> Result<Vec<f32>> {
    let mut detector = scene::SceneDetector::default();
    let mut scores = Vec::new();
    let mut bgra = Vec::new();
    read_frames(frames, |_, rgb, width, height| {
        to_bgra(rgb, &mut bgra);
        let score = match detector.update(&bgra, width, height) {
            Some(scene::FrameChange::Compared { score }) => score,
            Some(scene::FrameChange::Initial) => f32::INFINITY,
            None => anyhow::bail!("Could not score video frame"),
        };
        scores.push(score);
        Ok(())
    })?;
    Ok(scores)
}

fn select_scenes(scores: &[f32]) -> Vec<usize> {
    let duration = scores.len() as u64 * SAMPLE_TICKS;
    let scene_count = ((duration + TARGET_SCENE_TICKS / 2) / TARGET_SCENE_TICKS).max(1) as usize;
    let mut selected = vec![0];
    if scene_count == 1 {
        return selected;
    }

    let mut ranked: Vec<_> = (1..scores.len()).collect();
    ranked.sort_unstable_by(|&a, &b| scores[b].total_cmp(&scores[a]).then(a.cmp(&b)));
    let cutoff = scores[ranked[scene_count - 2]];
    let stronger = ranked.partition_point(|&frame| scores[frame] > cutoff);
    let tied_end = ranked.partition_point(|&frame| scores[frame] >= cutoff);
    selected.extend_from_slice(&ranked[..stronger]);

    // Only take as many ties as needed. Spread them out in time order so a
    // static shot doesn't get all of its boundaries in the first few frames.
    let remaining = scene_count - selected.len();
    let ties = &ranked[stronger..tied_end];
    for slot in 1..=remaining {
        selected.push(ties[slot * (ties.len() + 1) / (remaining + 1) - 1]);
    }
    selected.sort_unstable();
    selected
}

fn extract_scenes(frames: impl BufRead, selected: &[usize]) -> Result<Vec<Scene>> {
    let mut timeline = Vec::with_capacity(selected.len());
    let mut bgra = Vec::new();
    read_frames(frames, |frame, rgb, width, height| {
        if selected.get(timeline.len()) == Some(&frame) {
            to_bgra(rgb, &mut bgra);
            let colors: Vec<_> = palette::extract_palette(&bgra, width, height)
                .into_iter()
                .map(|color| [color.r, color.g, color.b])
                .collect();
            ensure!(
                !colors.is_empty(),
                "Could not extract palette for frame {frame}"
            );
            timeline.push(Scene {
                position_ticks: frame as u64 * SAMPLE_TICKS,
                colors,
            });
        }
        Ok(())
    })?;
    ensure!(
        timeline.len() == selected.len(),
        "Video ended before the last selected frame"
    );
    Ok(timeline)
}

fn read_frames(
    mut frames: impl BufRead,
    mut visit: impl FnMut(usize, &[u8], usize, usize) -> Result<()>,
) -> Result<()> {
    let mut header = String::new();
    let mut rgb = Vec::new();
    let mut frame = 0;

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
        visit(frame, &rgb, width, height)?;
        frame += 1;
    }

    Ok(())
}

fn to_bgra(rgb: &[u8], bgra: &mut Vec<u8>) {
    bgra.resize(rgb.len() / 3 * 4, 0);
    for (src, dst) in rgb.chunks_exact(3).zip(bgra.chunks_exact_mut(4)) {
        dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_strongest_changes_even_below_the_old_cutoff() {
        let mut frames = Vec::new();
        for frame in 0..80 {
            let rgb = match frame {
                0..15 => [255, 0, 0],
                15..32 => [240, 0, 0],
                32..60 => [0, 0, 255],
                _ => [0, 0, 225],
            };
            frames.extend(b"P6\n2 1\n255\n");
            frames.extend(rgb.repeat(2));
        }

        let scores = score_frames(frames.as_slice()).unwrap();
        let selected = select_scenes(&scores);
        assert_eq!(selected, [0, 32, 60]);
        let timeline = extract_scenes(frames.as_slice(), &selected).unwrap();
        assert_eq!(timeline.len(), 3);
        assert_eq!(timeline[0].position_ticks, 0);
        assert_eq!(timeline[0].colors, [[255, 0, 0]]);
        assert_eq!(timeline[1].position_ticks, 32 * SAMPLE_TICKS);
        assert_eq!(timeline[1].colors, [[0, 0, 255]]);
        assert_eq!(timeline[2].position_ticks, 60 * SAMPLE_TICKS);
        assert_eq!(timeline[2].colors, [[0, 0, 225]]);
    }

    #[test]
    fn spreads_out_tied_scores_and_keeps_one_scene_for_a_short_clip() {
        assert_eq!(select_scenes(&[0.0; 80]), [0, 26, 53]);
        assert_eq!(select_scenes(&[0.0; 8]), [0]);
    }
}
