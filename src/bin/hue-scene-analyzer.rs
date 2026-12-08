use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::process::{ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use anyhow::{Context, Result, ensure};
use quantette::deps::palette::{Srgb, cast};
use serde::Serialize;
use tempfile::{SpooledTempFile, spooled_tempfile};

#[path = "../palette.rs"]
mod palette;
#[path = "../scene.rs"]
mod scene;

const MAX_EDGE: usize = 320;
const TARGET_SCENE_TICKS: u64 = 40_000_000;
const SAMPLE_MEMORY_BYTES: usize = 8 * 1024 * 1024;
const SAMPLE_LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Scene {
    position_ticks: u64,
    colors: Vec<[u8; 3]>,
}

#[derive(Clone, Copy)]
struct FrameScore {
    position_ticks: u64,
    change: f32,
}

#[derive(Debug, PartialEq)]
struct SelectedFrame {
    index: usize,
    position_ticks: u64,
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
        with_frames(ffmpeg, file, stream_map, |frames, timestamps| {
            score_frames(frames, timestamps.into_iter(), |position| {
                *received_video = true;
                report(position, duration.unwrap_or(0), 0, 90);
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
        None => with_frames(ffmpeg, file, &stream_map, |frames, timestamps| {
            extract_scenes(frames, timestamps.into_iter(), &selected, |processed| {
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
    read: impl FnOnce(BufReader<ChildStdout>, Receiver<u64>) -> Result<T>,
) -> Result<T> {
    let filter = format!("scale={MAX_EDGE}:{MAX_EDGE}:force_original_aspect_ratio=decrease");
    let mut ffmpeg = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-xerror"])
        .args([
            "-protocol_whitelist",
            "file,pipe",
            "-threads",
            "2",
            "-fflags",
            "+genpts",
            "-filter_threads",
            "1",
            "-i",
        ])
        .arg(file)
        .args(["-map", stream_map, "-an", "-sn", "-dn", "-vf", &filter])
        // PPM has no timestamps. Request one timestamp per encoded frame on stderr,
        // in Jellyfin's 100 ns units, without rounding frames to a constant rate.
        .args([
            "-threads",
            "1",
            "-c:v",
            "ppm",
            "-pix_fmt",
            "rgb24",
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            "1:10000000",
            "-stats_enc_pre",
            "/dev/stderr",
            "-stats_enc_pre_fmt",
            "frame-ticks:{pts}",
            "-f",
            "image2pipe",
            "pipe:1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Could not start FFmpeg")?;

    let frames = BufReader::new(ffmpeg.stdout.take().unwrap());
    let diagnostics = BufReader::new(ffmpeg.stderr.take().unwrap());
    let (send, timestamps) = mpsc::channel();
    let reader = thread::spawn(move || read_timestamps(diagnostics, send));
    let result = read(frames, timestamps);
    if result.is_err() {
        let _ = ffmpeg.kill();
    }
    let status = ffmpeg.wait()?;
    reader.join().expect("FFmpeg timestamp reader panicked")?;
    let result = result?;
    ensure!(status.success(), "FFmpeg failed: {status}");
    Ok(result)
}

fn read_timestamps(mut diagnostics: impl BufRead, timestamps: Sender<u64>) -> Result<()> {
    let mut buffer = Vec::new();
    while diagnostics.read_until(b'\n', &mut buffer)? != 0 {
        let line = String::from_utf8_lossy(&buffer);
        if let Some(ticks) = line.trim_end().strip_prefix("frame-ticks:") {
            let ticks: i64 = ticks
                .parse()
                .context("Invalid frame timestamp from FFmpeg")?;
            if timestamps.send(ticks.max(0) as u64).is_err() {
                break;
            }
        } else {
            eprint!("{line}");
        }
        buffer.clear();
    }
    Ok(())
}

fn score_frames(
    frames: impl BufRead,
    timestamps: impl Iterator<Item = u64>,
    mut progress: impl FnMut(u64),
) -> Result<(Vec<FrameScore>, Option<SampleStore>)> {
    let mut detector = scene::SceneDetector::default();
    let mut scores: Vec<FrameScore> = Vec::new();
    let mut store = Some(SampleStore::new());
    let mut samples = Vec::new();
    read_frames(frames, timestamps, |_, position, pixels, width, height| {
        let change = match detector.update(pixels, width, height) {
            scene::FrameChange::Compared { score } => score,
            scene::FrameChange::Initial => f32::INFINITY,
        };
        // Do not schedule duplicate or backward timestamps from irregular media.
        let position_ticks = scores
            .last()
            .map_or(position, |previous| position.max(previous.position_ticks));
        scores.push(FrameScore {
            position_ticks,
            change,
        });
        if let Some(active_store) = &mut store {
            palette::sample_frame(pixels, width, height, &mut samples);
            if active_store.append(&samples).is_err() {
                store = None;
            }
        }
        progress(position_ticks);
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
        selected: &[SelectedFrame],
        mut progress: impl FnMut(usize),
    ) -> Result<Vec<Scene>> {
        let mut bytes = Vec::new();
        selected
            .iter()
            .enumerate()
            .map(|(index, frame)| {
                let start = self.offsets[frame.index];
                bytes.resize((self.offsets[frame.index + 1] - start) as usize, 0);
                self.file.seek(SeekFrom::Start(start))?;
                self.file.read_exact(&mut bytes)?;
                let scene = scene_from_samples(frame, cast::from_component_slice(&bytes))?;
                progress(index + 1);
                Ok(scene)
            })
            .collect()
    }
}

fn select_scenes(scores: &[FrameScore]) -> Vec<SelectedFrame> {
    let last = scores.last().unwrap().position_ticks;
    let average_interval =
        (last - scores[0].position_ticks) / scores.len().saturating_sub(1).max(1) as u64;
    let duration = last.saturating_add(average_interval);
    let mut ranked: Vec<_> = (1..scores.len())
        .filter(|&frame| scores[frame].position_ticks > scores[frame - 1].position_ticks)
        .collect();
    let scene_count =
        ((duration.saturating_add(TARGET_SCENE_TICKS / 2) / TARGET_SCENE_TICKS).max(1) as usize)
            .min(ranked.len() + 1);
    let mut selected = vec![SelectedFrame {
        index: 0,
        position_ticks: 0,
    }];
    if scene_count == 1 {
        return selected;
    }

    ranked.sort_unstable_by(|&a, &b| {
        scores[b]
            .change
            .total_cmp(&scores[a].change)
            .then(a.cmp(&b))
    });
    let cutoff = scores[ranked[scene_count - 2]].change;
    let stronger = ranked.partition_point(|&frame| scores[frame].change > cutoff);
    let tied_end = ranked.partition_point(|&frame| scores[frame].change >= cutoff);
    let select = |index: usize| SelectedFrame {
        index,
        position_ticks: scores[index].position_ticks,
    };
    selected.extend(ranked[..stronger].iter().copied().map(select));

    // Only take as many ties as needed. Spread them out in time order so a
    // static shot doesn't get all of its boundaries in the first few frames.
    let remaining = scene_count - selected.len();
    let ties = &ranked[stronger..tied_end];
    for slot in 1..=remaining {
        selected.push(select(ties[slot * (ties.len() + 1) / (remaining + 1) - 1]));
    }
    selected.sort_unstable_by_key(|frame| frame.index);
    selected
}

fn extract_scenes(
    frames: impl BufRead,
    timestamps: impl Iterator<Item = u64>,
    selected: &[SelectedFrame],
    mut progress: impl FnMut(usize),
) -> Result<Vec<Scene>> {
    let mut timeline = Vec::with_capacity(selected.len());
    let mut samples = Vec::new();
    read_frames(frames, timestamps, |index, _, pixels, width, height| {
        if let Some(frame) = selected
            .get(timeline.len())
            .filter(|frame| frame.index == index)
        {
            palette::sample_frame(pixels, width, height, &mut samples);
            timeline.push(scene_from_samples(frame, &samples)?);
        }
        progress(index + 1);
        Ok(())
    })?;
    ensure!(
        timeline.len() == selected.len(),
        "Video ended before the last selected frame"
    );
    Ok(timeline)
}

fn scene_from_samples(frame: &SelectedFrame, samples: &[Srgb<u8>]) -> Result<Scene> {
    let colors: Vec<_> = palette::rank_palette(samples)
        .into_iter()
        .map(|color| [color.r, color.g, color.b])
        .collect();
    ensure!(
        !colors.is_empty(),
        "Could not extract palette for frame {}",
        frame.index
    );
    Ok(Scene {
        position_ticks: frame.position_ticks,
        colors,
    })
}

fn read_frames(
    mut frames: impl BufRead,
    mut timestamps: impl Iterator<Item = u64>,
    mut visit: impl FnMut(usize, u64, &[Srgb<u8>], usize, usize) -> Result<()>,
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
        let position = timestamps
            .next()
            .context("Missing frame timestamp from FFmpeg")?;
        visit(
            frame,
            position,
            cast::from_component_slice(&rgb),
            width,
            height,
        )?;
        frame += 1;
    }

    ensure!(
        timestamps.next().is_none(),
        "Extra frame timestamp from FFmpeg"
    );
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

        // The extra gap makes the 32nd frame land between the previous 150 ms samples.
        let positions = (0..80).map(|frame| frame * 1_500_000 + u64::from(frame >= 32) * 70_000);
        let (scores, samples) = score_frames(frames.as_slice(), positions.clone(), |_| {}).unwrap();
        let selected = select_scenes(&scores);
        assert_eq!(
            selected.iter().map(|frame| frame.index).collect::<Vec<_>>(),
            [0, 32, 60]
        );
        let timeline = extract_scenes(frames.as_slice(), positions, &selected, |_| {}).unwrap();
        assert_eq!(
            samples.unwrap().extract_scenes(&selected, |_| {}).unwrap(),
            timeline
        );
        assert_eq!(timeline.len(), 3);
        assert_eq!(timeline[0].position_ticks, 0);
        assert_eq!(timeline[0].colors, [[255, 0, 0]]);
        assert_eq!(timeline[1].position_ticks, 48_070_000);
        assert_eq!(timeline[1].colors, [[0, 0, 255]]);
        assert_eq!(timeline[2].position_ticks, 90_070_000);
        assert_eq!(timeline[2].colors, [[0, 0, 225]]);
    }

    #[test]
    fn spreads_out_tied_scores_and_keeps_one_scene_for_a_short_clip() {
        let scores: Vec<_> = (0..80)
            .map(|frame| FrameScore {
                position_ticks: frame * 1_500_000,
                change: 0.0,
            })
            .collect();
        assert_eq!(
            select_scenes(&scores)
                .iter()
                .map(|frame| frame.index)
                .collect::<Vec<_>>(),
            [0, 26, 53]
        );
        assert_eq!(
            select_scenes(&scores[..8]),
            [SelectedFrame {
                index: 0,
                position_ticks: 0
            }]
        );
    }
}
