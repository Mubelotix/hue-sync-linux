use quantette::deps::palette::{FromColor, Hsv, Srgb};

const DETECTION_LONG_EDGE: usize = 320;
#[derive(Debug, PartialEq)]
pub(crate) enum FrameChange {
    Initial,
    Compared { score: f32 },
}

#[derive(Default)]
pub(crate) struct SceneDetector {
    dimensions: (usize, usize),
    previous: Vec<[u8; 3]>,
}

impl SceneDetector {
    pub(crate) fn update(
        &mut self,
        data: &[u8],
        width: usize,
        height: usize,
    ) -> Option<FrameChange> {
        if width == 0 || height == 0 || width > data.len() / 4 / height {
            return None;
        }

        let current = downsample_hsv(data, width, height);
        let previous = std::mem::replace(&mut self.previous, current);
        if self.dimensions != (width, height) {
            self.dimensions = (width, height);
            return Some(FrameChange::Initial);
        }

        let change: u32 = previous
            .iter()
            .zip(&self.previous)
            .map(|(a, b)| {
                u32::from(a[0].abs_diff(b[0]))
                    + u32::from(a[1].abs_diff(b[1]))
                    + u32::from(a[2].abs_diff(b[2]))
            })
            .sum();
        // Match PySceneDetect's ContentDetector: mean absolute HSV change.
        let score = change as f32 / (3 * self.previous.len()) as f32;
        Some(FrameChange::Compared { score })
    }
}

fn downsample_hsv(data: &[u8], width: usize, height: usize) -> Vec<[u8; 3]> {
    let longest = width.max(height).max(DETECTION_LONG_EDGE);
    let columns = (width * DETECTION_LONG_EDGE / longest).max(1);
    let rows = (height * DETECTION_LONG_EDGE / longest).max(1);
    let mut pixels = Vec::with_capacity(rows * columns);

    // Box-average the input in RGB before converting, to avoid aliasing thin features.
    for row in 0..rows {
        let top = row * height / rows;
        let bottom = (row + 1) * height / rows;
        for column in 0..columns {
            let left = column * width / columns;
            let right = (column + 1) * width / columns;
            let mut red = 0u32;
            let mut green = 0u32;
            let mut blue = 0u32;
            for y in top..bottom {
                let offset = 4 * y * width;
                for pixel in data[offset + 4 * left..offset + 4 * right].chunks_exact(4) {
                    blue += u32::from(pixel[0]);
                    green += u32::from(pixel[1]);
                    red += u32::from(pixel[2]);
                }
            }
            let count = ((right - left) * (bottom - top)) as u32;
            let average = |sum| ((sum + count / 2) / count) as u8;
            let rgb = Srgb::new(average(red), average(green), average(blue));
            let (hue, saturation, value) =
                Hsv::from_color(rgb.into_format::<f32>()).into_components();
            // OpenCV expresses hue in half-degrees and saturation/value as bytes.
            pixels.push([
                ((hue.into_positive_degrees() / 2.0).round() as u8) % 180,
                (saturation * 255.0).round() as u8,
                (value * 255.0).round() as u8,
            ]);
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_a_cut_even_when_the_color_histogram_is_identical() {
        let mut detector = SceneDetector::default();
        let red_then_blue = [0, 0, 255, 0, 255, 0, 0, 0];
        let blue_then_red = [255, 0, 0, 0, 0, 0, 255, 0];
        assert_eq!(
            detector.update(&red_then_blue, 2, 1),
            Some(FrameChange::Initial)
        );
        assert_eq!(
            detector.update(&red_then_blue, 2, 1),
            Some(FrameChange::Compared { score: 0.0 })
        );
        assert_eq!(
            detector.update(&blue_then_red, 2, 1),
            Some(FrameChange::Compared { score: 40.0 })
        );
        assert_eq!(
            detector.update(&blue_then_red, 2, 1),
            Some(FrameChange::Compared { score: 0.0 })
        );
    }

    #[test]
    fn skips_small_changes_and_recovers_after_a_missing_frame() {
        let mut detector = SceneDetector::default();
        let frame = [20, 40, 100, 0];
        assert_eq!(detector.update(&frame[..3], 1, 1), None);
        assert_eq!(detector.update(&frame, 1, 1), Some(FrameChange::Initial));
        assert_eq!(detector.update(&frame[..3], 1, 1), None);
        let Some(FrameChange::Compared { score }) = detector.update(&[21, 41, 101, 0], 1, 1) else {
            panic!("Expected a comparison with the last valid frame");
        };
        assert!(score < 2.0);
    }
}
