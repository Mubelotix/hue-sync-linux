use quantette::deps::palette::{FromColor, Hsv, Srgb};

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
        pixels: &[Srgb<u8>],
        width: usize,
        height: usize,
    ) -> FrameChange {
        if self.dimensions != (width, height) {
            self.dimensions = (width, height);
            self.previous.clear();
            self.previous.extend(pixels.iter().copied().map(hsv_bytes));
            return FrameChange::Initial;
        }

        let change: u32 = pixels
            .iter()
            .zip(&mut self.previous)
            .map(|(&pixel, previous)| {
                let [h, s, v] = hsv_bytes(pixel);
                let [old_h, old_s, old_v] = std::mem::replace(previous, [h, s, v]);
                u32::from(h.abs_diff(old_h))
                    + u32::from(s.abs_diff(old_s))
                    + u32::from(v.abs_diff(old_v))
            })
            .sum();
        // Match PySceneDetect's ContentDetector: mean absolute HSV change.
        let score = change as f32 / (3 * self.previous.len()) as f32;
        FrameChange::Compared { score }
    }
}

fn hsv_bytes(rgb: Srgb<u8>) -> [u8; 3] {
    let (hue, saturation, value) = Hsv::from_color(rgb.into_format::<f32>()).into_components();
    // OpenCV expresses hue in half-degrees and saturation/value as bytes.
    [
        ((hue.into_positive_degrees() / 2.0).round() as u8) % 180,
        (saturation * 255.0).round() as u8,
        (value * 255.0).round() as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_a_cut_even_when_the_color_histogram_is_identical() {
        let mut detector = SceneDetector::default();
        let red_then_blue = [Srgb::new(255, 0, 0), Srgb::new(0, 0, 255)];
        let blue_then_red = [Srgb::new(0, 0, 255), Srgb::new(255, 0, 0)];
        assert_eq!(detector.update(&red_then_blue, 2, 1), FrameChange::Initial);
        assert_eq!(
            detector.update(&red_then_blue, 2, 1),
            FrameChange::Compared { score: 0.0 }
        );
        assert_eq!(
            detector.update(&blue_then_red, 2, 1),
            FrameChange::Compared { score: 40.0 }
        );
        assert_eq!(
            detector.update(&blue_then_red, 2, 1),
            FrameChange::Compared { score: 0.0 }
        );
    }

    #[test]
    fn skips_small_changes_and_resets_after_a_size_change() {
        let mut detector = SceneDetector::default();
        let pixel = Srgb::new(100, 40, 20);
        assert_eq!(detector.update(&[pixel], 1, 1), FrameChange::Initial);
        assert_eq!(detector.update(&[pixel; 2], 2, 1), FrameChange::Initial);
        let FrameChange::Compared { score } = detector.update(&[Srgb::new(101, 41, 21); 2], 2, 1)
        else {
            panic!("Expected a comparison with the last valid frame");
        };
        assert!(score < 2.0);
    }
}
