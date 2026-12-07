use std::collections::BTreeMap;

use quantette::deps::palette::{FromColor, Oklab, Srgb};
use quantette::{PaletteSize, Pipeline};

const SAMPLE_LONG_EDGE: usize = 96;
const CLUSTER_COUNT: u8 = 24;
const PALETTE_SIZE: usize = 8;
const DIVERSITY_DISTANCE: f32 = 0.28;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ColorStats {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub count: u32,
    pub score: f32,
}

struct Candidate {
    stats: ColorStats,
    lab: Oklab,
    base_score: f32,
}

pub(crate) fn extract_palette(data: &[u8], width: usize, height: usize) -> Vec<ColorStats> {
    rank_palette(&sample_frame(data, width, height))
}

fn sample_frame(data: &[u8], width: usize, height: usize) -> Vec<Srgb<u8>> {
    if width == 0 || height == 0 || width > data.len() / 4 / height {
        return Vec::new();
    }

    // Sample the centers of a 2D grid, preserving the frame's aspect ratio.
    let longest = width.max(height).max(SAMPLE_LONG_EDGE);
    let columns = (width * SAMPLE_LONG_EDGE / longest).max(1);
    let rows = (height * SAMPLE_LONG_EDGE / longest).max(1);
    let mut pixels = Vec::with_capacity(rows * columns);
    for row in 0..rows {
        let y = (2 * row + 1) * height / (2 * rows);
        for column in 0..columns {
            let x = (2 * column + 1) * width / (2 * columns);
            let offset = 4 * (y * width + x);
            pixels.push(Srgb::new(data[offset + 2], data[offset + 1], data[offset]));
        }
    }
    pixels
}

fn rank_palette(pixels: &[Srgb<u8>]) -> Vec<ColorStats> {
    let pipeline = Pipeline::new().palette_size(PaletteSize::from_u8_clamped(CLUSTER_COUNT));
    let Ok(input) = pipeline.input_slice(pixels) else {
        return Vec::new();
    };
    let (palette, counts) = input.output_srgb8_palette_and_counts();
    let mut populations = BTreeMap::new();
    for (&color, &count) in palette
        .iter()
        .zip(counts.iter())
        .filter(|(_, count)| **count > 0)
    {
        // Distinct centroids can round to the same sRGB triplet.
        *populations
            .entry([color.red, color.green, color.blue])
            .or_insert(0u32) += count;
    }

    let mut candidates: Vec<_> = populations
        .into_iter()
        .map(|([r, g, b], count)| {
            let lab = rgb_to_lab(r, g, b);
            let score = salience(count as f32 / pixels.len() as f32, lab);
            Candidate {
                stats: ColorStats {
                    r,
                    g,
                    b,
                    count,
                    score,
                },
                lab,
                base_score: score,
            }
        })
        .collect();

    let limit = PALETTE_SIZE.min(candidates.len());
    let mut ranked = Vec::with_capacity(limit);
    for _ in 0..limit {
        let (index, _) = candidates
            .iter()
            .enumerate()
            .max_by(|(i, a), (j, b)| {
                a.stats
                    .score
                    .total_cmp(&b.stats.score)
                    .then_with(|| j.cmp(i))
            })
            .expect("one candidate remains for each selection");
        let chosen = candidates.remove(index);
        ranked.push(chosen.stats);

        // Down-rank near-duplicates, but keep useful shades when there is little variety.
        for candidate in &mut candidates {
            let diversity = (lab_distance(chosen.lab, candidate.lab) / DIVERSITY_DISTANCE).min(1.0);
            candidate.stats.score = candidate.stats.score.min(candidate.base_score * diversity);
        }
    }
    ranked
}

fn salience(share: f32, lab: Oklab) -> f32 {
    // Square-root coverage favors substantial regions while giving accents a chance.
    // Ramp up the chroma boost for clusters below 0.5% so a few pixels don't dominate.
    let support = (share / 0.005).min(1.0);
    let chroma = (lab.a.hypot(lab.b) / 0.20).min(1.0);
    let vibrancy = 1.0 + 8.0 * support * chroma.powi(2);
    let visibility = 0.1 + 0.9 * (lab.l / 0.25).min(1.0);
    share.sqrt() * vibrancy * visibility
}

fn rgb_to_lab(r: u8, g: u8, b: u8) -> Oklab {
    Oklab::from_color(Srgb::new(r, g, b).into_format::<f32>())
}

fn lab_distance(a: Oklab, b: Oklab) -> f32 {
    ((a.l - b.l).powi(2) + (a.a - b.a).powi(2) + (a.b - b.b).powi(2)).sqrt()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_small_bgrx_frames_and_rejects_truncation() {
        let frame = [25, 50, 100, 0, 60, 120, 240, 0];
        assert_eq!(
            sample_frame(&frame, 2, 1),
            [Srgb::new(100, 50, 25), Srgb::new(240, 120, 60)]
        );
        assert!(sample_frame(&frame[..7], 2, 1).is_empty());
    }

    #[test]
    fn balances_vibrancy_and_coverage() {
        let gray = rgb_to_lab(128, 128, 128);
        let red = rgb_to_lab(255, 0, 0);
        assert!(salience(0.10, red) > salience(0.90, gray));
        assert!(salience(0.001, red) < salience(0.999, gray));
    }

    #[test]
    fn prefers_a_distinct_second_color_and_keeps_other_shades() {
        let mut pixels = vec![Srgb::new(230, 15, 20); 320];
        pixels.extend([Srgb::new(200, 15, 20); 280]);
        pixels.extend([Srgb::new(15, 100, 240); 200]);
        let palette = rank_palette(&pixels);
        assert_eq!(palette.len(), 3);
        assert!(palette[0].r > palette[0].b);
        assert!(palette[1].b > palette[1].r);
        assert!(palette[2].r > palette[2].b);
    }
}
