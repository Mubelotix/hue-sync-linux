use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::process::{ChildStdout, Command, Stdio};

use anyhow::{Context, Result, ensure};
use quantette::deps::palette::{Srgb, cast};
use serde::Serialize;
use tempfile::{SpooledTempFile, spooled_tempfile};

#[path = "../palette.rs"]
mod palette;
#[path = "../scene.rs"]
mod scene;

const MAX_EDGE: usize = 320;
// Matches FFmpeg's 20/3 frames per second below, in Jellyfin's 100 ns units.
const SAMPLE_TICKS: u64 = 1_500_000;
const TARGET_SCENE_TICKS: u64 = 40_000_000;
const SAMPLE_MEMORY_BYTES: usize = 8 * 1024 * 1024;
const SAMPLE_LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Scene {
    position_ticks: u64,
    colors: Vec<[u8; 3]>,
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let (ffmpeg, file, stream_index, duration) = match args.as_slice() {
        [ffmpeg, file, stream_index] => (ffmpeg, file, stream_index, None),
        [ffmpeg, file, stream_index, duration] => (
            ffmpeg,
            file,
            stream_index,
            Some(
                duration
                    .to_str()
                    .context("Invalid duration")?
                    .parse::<u64>()?,
            ),
        ),
        _ => anyhow::bail!(
            "Usage: hue-scene-analyzer FFMPEG MEDIA_FILE VIDEO_STREAM_INDEX [DURATION_TICKS]"
        ),
    };
    let stream_index: u32 = stream_index
        .to_str()
        .context("Invalid video stream index")?
        .parse()?;
    let mut last_percent = 0;
    let mut report = |done: u64, total: u64, start: u64, span: u64| {
        if duration.is_some() && total > 0 {
            let percent = start + done.min(total).saturating_mul(span) / total;
            if percent > last_percent {
                eprintln!("analysis-progress:{percent}");
                last_percent = percent;
            }
        }
    };
    let mut stream_map = format!("0:{stream_index}");
    let mut received_video = false;
    let mut score = |stream_map: &str, received_video: &mut bool| {
        with_frames(ffmpeg, file, stream_map, |frames| {
            score_frames(frames, |processed| {
                *received_video = true;
                report(
                    processed as u64 * SAMPLE_TICKS,
                    duration.unwrap_or(0),
                    0,
                    90,
                );
            })
        })
    };
    let result = score(&stream_map, &mut received_video);
    let (scores, samples) = if received_video {
        result?
    } else {
        // Jellyfin's saved index can refer to a different stream in the file on disk.
        // Uppercase V excludes attached pictures and cover art.
        stream_map = "0:V:0".into();
        score(&stream_map, &mut received_video).context("Could not read the first video track")?
    };
    ensure!(!scores.is_empty(), "FFmpeg produced no usable video frames");
    let selected = select_scenes(&scores);
    report(1, 1, 0, 90);
    let timeline = match samples.and_then(|mut store| {
        store
            .extract_scenes(&selected, |processed| {
                report(processed as u64, selected.len() as u64, 90, 9);
            })
            .ok()
    }) {
        Some(timeline) => timeline,
        // A full or unwritable temporary filesystem must not prevent analysis.
        None => with_frames(ffmpeg, file, &stream_map, |frames| {
            extract_scenes(frames, &selected, |processed| {
                report(processed as u64, scores.len() as u64, 90, 9);
            })
        })?,
    };
    serde_json::to_writer(io::stdout().lock(), &timeline)?;
    Ok(())
}

fn with_frames<T>(
    ffmpeg: &OsStr,
    file: &OsStr,
    stream_map: &str,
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
        .args(["-map", stream_map, "-an", "-sn", "-dn", "-vf", &filter])
        // Without an explicit format, the PPM encoder can emit 16-bit RGB for 10-bit sources.
        .args([
            "-threads",
            "1",
            "-c:v",
            "ppm",
            "-pix_fmt",
            "rgb24",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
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

fn score_frames(
    frames: impl BufRead,
    mut progress: impl FnMut(usize),
) -> Result<(Vec<f32>, Option<SampleStore>)> {
    let mut detector = scene::SceneDetector::default();
    let mut scores = Vec::new();
    let mut store = Some(SampleStore::new());
    let mut samples = Vec::new();
    read_frames(frames, |_, pixels, width, height| {
        let score = match detector.update(pixels, width, height) {
            scene::FrameChange::Compared { score } => score,
            scene::FrameChange::Initial => f32::INFINITY,
        };
        scores.push(score);
        if let Some(active_store) = &mut store {
            palette::sample_frame(pixels, width, height, &mut samples);
            if active_store.append(&samples).is_err() {
                store = None;
            }
        }
        progress(scores.len());
        Ok(())
    })?;
    Ok((scores, store))
}

// Scene selection needs the scores for the whole video. Save just the RGB grid
// used by the palette algorithm so that we can quantize the winners without
// decoding the video again. Large grids spill to an anonymous temporary file.
struct SampleStore {
    file: SpooledTempFile,
    offsets: Vec<u64>,
}

impl SampleStore {
    fn new() -> Self {
        Self {
            file: spooled_tempfile(SAMPLE_MEMORY_BYTES),
            offsets: vec![0],
        }
    }

    fn append(&mut self, samples: &[Srgb<u8>]) -> Result<()> {
        let bytes = cast::into_component_slice(samples);
        let end = self.offsets.last().unwrap() + bytes.len() as u64;
        ensure!(
            end <= SAMPLE_LIMIT_BYTES,
            "Palette samples exceed temporary storage limit"
        );
        self.file.write_all(bytes)?;
        self.offsets.push(end);
        Ok(())
    }

    fn extract_scenes(
        &mut self,
        selected: &[usize],
        mut progress: impl FnMut(usize),
    ) -> Result<Vec<Scene>> {
        let mut bytes = Vec::new();
        selected
            .iter()
            .enumerate()
            .map(|(index, &frame)| {
                let start = self.offsets[frame];
                bytes.resize((self.offsets[frame + 1] - start) as usize, 0);
                self.file.seek(SeekFrom::Start(start))?;
                self.file.read_exact(&mut bytes)?;
                let scene = scene_from_samples(frame, cast::from_component_slice(&bytes))?;
                progress(index + 1);
                Ok(scene)
            })
            .collect()
    }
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

fn extract_scenes(
    frames: impl BufRead,
    selected: &[usize],
    mut progress: impl FnMut(usize),
) -> Result<Vec<Scene>> {
    let mut timeline = Vec::with_capacity(selected.len());
    let mut samples = Vec::new();
    read_frames(frames, |frame, pixels, width, height| {
        if selected.get(timeline.len()) == Some(&frame) {
            palette::sample_frame(pixels, width, height, &mut samples);
            timeline.push(scene_from_samples(frame, &samples)?);
        }
        progress(frame + 1);
        Ok(())
    })?;
    ensure!(
        timeline.len() == selected.len(),
        "Video ended before the last selected frame"
    );
    Ok(timeline)
}

fn scene_from_samples(frame: usize, samples: &[Srgb<u8>]) -> Result<Scene> {
    let colors: Vec<_> = palette::rank_palette(samples)
        .into_iter()
        .map(|color| [color.r, color.g, color.b])
        .collect();
    ensure!(
        !colors.is_empty(),
        "Could not extract palette for frame {frame}"
    );
    Ok(Scene {
        position_ticks: frame as u64 * SAMPLE_TICKS,
        colors,
    })
}

fn read_frames(
    mut frames: impl BufRead,
    mut visit: impl FnMut(usize, &[Srgb<u8>], usize, usize) -> Result<()>,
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
        visit(frame, cast::from_component_slice(&rgb), width, height)?;
        frame += 1;
    }

    Ok(())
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

        let (scores, samples) = score_frames(frames.as_slice(), |_| {}).unwrap();
        let selected = select_scenes(&scores);
        assert_eq!(selected, [0, 32, 60]);
        let timeline = extract_scenes(frames.as_slice(), &selected, |_| {}).unwrap();
        assert_eq!(
            samples.unwrap().extract_scenes(&selected, |_| {}).unwrap(),
            timeline
        );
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
