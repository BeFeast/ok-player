//! Find faces in a preview frame and compare them with the cast portraits the
//! library already has. Everything runs on this computer. Only numbers derived
//! from a portrait exist here, and only for as long as one film is prepared.

use image::RgbImage;
use std::cmp::Ordering;
use tract_onnx::prelude::*;

type Plan = Arc<TypedRunnableModel>;

/// OpenCV Zoo YuNet, MIT. Small enough to travel with the program.
const DETECTOR: &[u8] = include_bytes!("models/yunet_2023mar.onnx");
/// Side of the aligned face that the recognizer was trained on.
const FACE: usize = 112;
/// Eyes, nose and mouth corners of an aligned face, in pixels.
const TEMPLATE: [(f32, f32); 5] = [
    (38.2946, 51.6963),
    (73.5318, 51.5014),
    (56.0252, 71.7366),
    (41.5493, 92.3655),
    (70.7299, 92.2041),
];

pub(super) type Signature = Vec<f32>;

pub(super) struct Face {
    score: f32,
    bounds: [f32; 4],
    marks: [(f32, f32); 5],
}

pub(super) struct Engine {
    /// The frames of a film share one size, portraits often share another.
    detectors: Vec<((usize, usize), Plan)>,
    recognizer: Plan,
}

impl Engine {
    pub(super) fn new(recognizer: &[u8]) -> TractResult<Self> {
        Ok(Self {
            detectors: Vec::new(),
            recognizer: plan(recognizer, FACE, FACE)?,
        })
    }

    /// For pictures without faces, where the recognizer never runs.
    #[cfg(test)]
    pub(super) fn detector_only() -> Self {
        Self {
            detectors: Vec::new(),
            recognizer: plan(DETECTOR, 32, 32).unwrap(),
        }
    }

    pub(super) fn faces(&mut self, image: &RgbImage, minimum: f32) -> TractResult<Vec<Face>> {
        let (width, height) = (image.width() as usize, image.height() as usize);
        let size = (width.next_multiple_of(32), height.next_multiple_of(32));
        let position = self.detectors.iter().position(|(known, _)| *known == size);
        let detector = match position {
            Some(index) => self.detectors[index].1.clone(),
            None => {
                let fresh = plan(DETECTOR, size.0, size.1)?;
                if self.detectors.len() >= 3 {
                    self.detectors.remove(0);
                }
                self.detectors.push((size, fresh.clone()));
                fresh
            }
        };
        // The detector reads BGR and the frame sits in the top left corner.
        let mut input = tract_ndarray::Array4::<f32>::zeros((1, 3, size.1, size.0));
        for (x, y, pixel) in image.enumerate_pixels() {
            for channel in 0..3 {
                input[[0, 2 - channel, y as usize, x as usize]] = f32::from(pixel[channel]);
            }
        }
        let output = detector.run(tvec!(input.into_tensor().into()))?;
        let mut found = Vec::new();
        for (level, stride) in [8_usize, 16, 32].into_iter().enumerate() {
            let class = output[level].to_plain_array_view::<f32>()?;
            let object = output[3 + level].to_plain_array_view::<f32>()?;
            let boxes = output[6 + level].to_plain_array_view::<f32>()?;
            let marks = output[9 + level].to_plain_array_view::<f32>()?;
            let columns = size.0 / stride;
            let scale = stride as f32;
            for cell in 0..columns * (size.1 / stride) {
                let score =
                    (class[[0, cell, 0]].clamp(0., 1.) * object[[0, cell, 0]].clamp(0., 1.)).sqrt();
                if score < minimum {
                    continue;
                }
                let (column, row) = ((cell % columns) as f32, (cell / columns) as f32);
                let value = |index: usize| boxes[[0, cell, index]];
                let (w, h) = (value(2).exp() * scale, value(3).exp() * scale);
                let (x, y) = ((column + value(0)) * scale, (row + value(1)) * scale);
                found.push(Face {
                    score,
                    bounds: [x - w / 2., y - h / 2., w, h],
                    marks: std::array::from_fn(|n| {
                        (
                            (marks[[0, cell, 2 * n]] + column) * scale,
                            (marks[[0, cell, 2 * n + 1]] + row) * scale,
                        )
                    }),
                });
            }
        }
        Ok(distinct(found))
    }

    pub(super) fn signature(
        &self,
        image: &RgbImage,
        face: &Face,
    ) -> TractResult<Option<Signature>> {
        let Some(input) = aligned(image, &face.marks) else {
            return Ok(None);
        };
        let output = self.recognizer.run(tvec!(input.into_tensor().into()))?;
        let mut values: Vec<f32> = output[0]
            .to_plain_array_view::<f32>()?
            .iter()
            .copied()
            .collect();
        let length = values.iter().map(|v| v * v).sum::<f32>().sqrt();
        if !length.is_normal() {
            return Ok(None);
        }
        values.iter_mut().for_each(|v| *v /= length);
        Ok(Some(values))
    }
}

fn plan(bytes: &[u8], width: usize, height: usize) -> TractResult<Plan> {
    let mut bytes = bytes;
    // The detector file also records the sizes of its inner layers for a square
    // picture. Film frames are wide, so let those follow from the input.
    tract_onnx::onnx()
        .with_ignore_value_info(true)
        .with_ignore_output_shapes(true)
        .model_for_read(&mut bytes)?
        .with_input_fact(0, f32::fact([1, 3, height, width]).into())?
        .into_optimized()?
        .into_runnable()
}

impl Face {
    pub(super) fn area(&self) -> f32 {
        self.bounds[2] * self.bounds[3]
    }

    pub(super) fn height(&self) -> f32 {
        self.bounds[3]
    }

    fn overlap(&self, other: &Self) -> f32 {
        let span = |axis: usize| {
            let end = (self.bounds[axis] + self.bounds[axis + 2])
                .min(other.bounds[axis] + other.bounds[axis + 2]);
            (end - self.bounds[axis].max(other.bounds[axis])).max(0.)
        };
        let shared = span(0) * span(1);
        shared / (self.area() + other.area() - shared).max(f32::EPSILON)
    }
}

/// The detector reports one face from several neighbouring cells.
fn distinct(mut found: Vec<Face>) -> Vec<Face> {
    found.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(Ordering::Equal));
    let mut kept: Vec<Face> = Vec::new();
    for face in found {
        if kept.iter().all(|other| face.overlap(other) <= 0.3) {
            kept.push(face);
        }
    }
    kept
}

/// Rotate, scale and move the face so its marks land on the template.
fn aligned(image: &RgbImage, marks: &[(f32, f32); 5]) -> Option<tract_ndarray::Array4<f32>> {
    let center = |points: &[(f32, f32); 5]| {
        let sum = points.iter().fold((0., 0.), |s, p| (s.0 + p.0, s.1 + p.1));
        (sum.0 / 5., sum.1 / 5.)
    };
    // Solve from the template to the picture, which is also the direction in
    // which the output pixels are looked up.
    let (from, to) = (center(&TEMPLATE), center(marks));
    let (mut size, mut a, mut b) = (0., 0., 0.);
    for (t, m) in TEMPLATE.iter().zip(marks) {
        let (x, y) = (m.0 - to.0, m.1 - to.1);
        let (u, v) = (t.0 - from.0, t.1 - from.1);
        size += x * x + y * y;
        a += x * u + y * v;
        b += x * v - y * u;
    }
    let scale = a * a + b * b;
    if !size.is_normal() || !scale.is_normal() {
        return None;
    }
    let (a, b) = (a * size / scale, b * size / scale);
    let at = |x: i64, y: i64, channel: usize| {
        let inside =
            x >= 0 && y >= 0 && x < i64::from(image.width()) && y < i64::from(image.height());
        if inside {
            f32::from(image.get_pixel(x as u32, y as u32)[channel])
        } else {
            0.
        }
    };
    let mut face = tract_ndarray::Array4::<f32>::zeros((1, 3, FACE, FACE));
    for row in 0..FACE {
        for column in 0..FACE {
            let (u, v) = (column as f32 - from.0, row as f32 - from.1);
            let (x, y) = (to.0 + a * u + b * v, to.1 - b * u + a * v);
            let (left, top) = (x.floor(), y.floor());
            let (dx, dy) = (x - left, y - top);
            let (left, top) = (left as i64, top as i64);
            for channel in 0..3 {
                face[[0, channel, row, column]] = (at(left, top, channel) * (1. - dx)
                    + at(left + 1, top, channel) * dx)
                    * (1. - dy)
                    + (at(left, top + 1, channel) * (1. - dx)
                        + at(left + 1, top + 1, channel) * dx)
                        * dy;
            }
        }
    }
    Some(face)
}

/// Name a face only when one member of the cast is a clear match. A wrong name
/// is worse than none, so near ties stay unnamed.
pub(super) fn closest(face: &Signature, cast: &[Option<Signature>]) -> Option<usize> {
    let mut scores: Vec<(f32, usize)> = cast
        .iter()
        .enumerate()
        .filter_map(|(index, person)| {
            let person = person.as_ref()?;
            Some((face.iter().zip(person).map(|(a, b)| a * b).sum(), index))
        })
        .collect();
    scores.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(Ordering::Equal));
    let (best, index) = *scores.first()?;
    let next = scores.get(1).map_or(0., |score| score.0);
    (best >= 0.42 && best - next >= 0.08).then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The detector file describes a square picture. Frames and portraits are
    /// not square, and an error there once left every scene without names.
    #[test]
    fn the_detector_accepts_wide_frames_and_tall_portraits() {
        for (width, height) in [(960, 416), (384, 576)] {
            let detector = plan(DETECTOR, width, height).unwrap();
            let blank = tract_ndarray::Array4::<f32>::zeros((1, 3, height, width));
            let output = detector.run(tvec!(blank.into_tensor().into())).unwrap();
            assert_eq!(output.len(), 12);
            assert_eq!(output[0].shape(), [1, width / 8 * (height / 8), 1]);
        }
    }

    #[test]
    fn a_near_tie_stays_unnamed() {
        let face = vec![0.6, 0.8];
        let near = Some(vec![0.62, 0.78]);
        assert_eq!(
            closest(&face, &[Some(vec![1., 0.]), None, near.clone()]),
            Some(2)
        );
        assert_eq!(closest(&face, &[near.clone(), near]), None);
        assert_eq!(closest(&face, &[Some(vec![0.6, -0.8])]), None);
    }
}
