//! Bounded frame sampling and result selection. The platform supplies pixels,
//! OCR, labels and an optional feature distance from the reference frame.
use serde::Deserialize;

const MAX_SAMPLES: usize = 120;

#[must_use]
pub fn frame_times(through: f64, recent: bool) -> Vec<f64> {
    if !through.is_finite() || through <= 0.0 {
        return Vec::new();
    }
    let span = if recent { through.min(120.0) } else { through };
    let count = (span.ceil() as usize).clamp(1, MAX_SAMPLES);
    let stride = span / count as f64;
    (0..count)
        .map(|n| (through - (n as f64 + 0.5) * stride).max(0.0))
        .collect()
}

#[derive(Deserialize)]
pub struct Observation {
    pub time: f64,
    pub text: String,
    pub labels: String,
    pub distance: Option<f64>,
}

#[derive(Deserialize)]
pub struct Search {
    pub through: f64,
    pub query: String,
    pub similar: bool,
    pub frames: Vec<Observation>,
}

impl Search {
    /// Return positions in the caller's array. Suppress consecutive duplicates
    /// and the reference shot itself. A nearest neighbour is not an identity.
    #[must_use]
    pub fn results(&self) -> Vec<usize> {
        if !self.through.is_finite() || self.through < 0.0 || self.frames.len() > MAX_SAMPLES {
            return Vec::new();
        }
        let query = self.query.to_lowercase();
        let terms = query.split_whitespace().collect::<Vec<_>>();
        let mut hits = self
            .frames
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                if !f.time.is_finite() || !(0.0..=self.through).contains(&f.time) {
                    return None;
                }
                if self.similar {
                    let d = f.distance?;
                    return (d.is_finite() && d >= 0.0 && self.through - f.time >= 3.0)
                        .then_some((i, d));
                }
                let text = f.text.to_lowercase();
                let labels = f.labels.to_lowercase();
                let mut rank = 0.0;
                for term in &terms {
                    if !text.contains(term) {
                        if !labels.contains(term) {
                            return None;
                        }
                        rank += 1.0;
                    }
                }
                Some((i, rank))
            })
            .collect::<Vec<_>>();
        hits.sort_by(|&(i, a), &(j, b)| {
            a.total_cmp(&b)
                .then_with(|| self.frames[j].time.total_cmp(&self.frames[i].time))
        });
        let mut out: Vec<usize> = Vec::new();
        for (i, _) in hits {
            if out
                .iter()
                .all(|&j| (self.frames[i].time - self.frames[j].time).abs() >= 2.5)
            {
                out.push(i);
                if out.len() == 24 {
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_times_never_sample_the_future_or_skip_a_short_clip() {
        assert!(frame_times(f64::NAN, true).is_empty());
        assert!(frame_times(-3.0, false).is_empty());
        assert_eq!(frame_times(0.5, false), vec![0.25]);
        let times = frame_times(7200.0, false);
        assert_eq!(times.len(), 120);
        assert_eq!(times[0], 7170.0);
        assert_eq!(times[119], 30.0);
        assert_eq!(frame_times(7200.0, true)[119], 7080.5);
    }

    #[test]
    fn rank_evidence_and_suppress_neighboring_and_future_frames() {
        let obs = |time, text: &str, labels: &str, distance| Observation {
            time,
            text: text.into(),
            labels: labels.into(),
            distance,
        };
        let mut search = Search {
            through: 20.0,
            query: "сИнИй  порт".into(),
            similar: false,
            frames: vec![
                obs(2.0, "СИНИЙ ПОРТ", "", Some(0.3)),
                obs(3.0, "Синий порт", "", Some(0.5)),
                obs(10.0, "порт", "синий", Some(0.1)),
                obs(19.0, "ПОРТ", "", Some(0.0)),
                obs(22.0, "синий порт", "", Some(0.0)),
                obs(15.0, "", "", None),
            ],
        };
        assert_eq!(search.results(), [1, 2]);
        search.similar = true;
        assert_eq!(search.results(), [2, 0]);
    }
}
