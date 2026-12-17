//! In-memory rehearsal policy. The transport owns A–B and the media clock.
//! This module never infers singer identity or modifies the lyrics document.
use super::LrcDocument;
use crate::ab_loop::AbLoopPoints;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Solo,
    Duet,
    A,
    B,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hints {
    #[default]
    Words,
    Initials,
    Rhythm,
    Fade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    A,
    B,
}

/// One entry per line in duet mode, with gaps unassigned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PracticeView {
    pub role: Role,
    pub hints: Hints,
    pub parts: Vec<Option<Part>>,
    pub pass: Option<u32>,
    pub guide_percent: Option<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct Practice {
    pub role: Role,
    pub hints: Hints,
    pub phrase: Option<Phrase>,
}

impl Practice {
    /// Return the Stage-only projection. For a soloist practising one half of
    /// a duet the partner always has the full words. Keep all UTF-16 indices
    /// intact so timed words still light up after hiding the text.
    pub fn project<'a>(
        &self,
        lines: impl Iterator<Item = (&'a mut String, bool)>,
    ) -> Option<PracticeView> {
        if self.role == Role::Solo && self.hints == Hints::Words && self.phrase.is_none() {
            return None;
        }
        let pass = self.phrase.as_ref().map(|p| p.pass);
        let hints = match (self.hints, pass) {
            (Hints::Fade, Some(2)) => Hints::Initials,
            (Hints::Fade, Some(3..)) => Hints::Rhythm,
            (Hints::Fade, _) => Hints::Words,
            (other, _) => other,
        };
        let mut next = Part::A;
        let mut parts = Vec::new();
        for (text, gap) in lines {
            let part = if self.role == Role::Solo || gap {
                None
            } else {
                let part = next;
                next = if next == Part::A { Part::B } else { Part::A };
                Some(part)
            };
            if self.role != Role::Solo {
                parts.push(part);
            }
            let partner = matches!(
                (self.role, part),
                (Role::A, Some(Part::B)) | (Role::B, Some(Part::A))
            );
            if !gap && !partner && hints != Hints::Words {
                *text = mask(text, hints);
            }
        }
        Some(PracticeView {
            role: self.role,
            hints: self.hints,
            parts,
            pass,
            guide_percent: self.phrase.as_ref().and_then(Phrase::guide_percent),
        })
    }
}

fn mask(text: &str, hints: Hints) -> String {
    let mut masked = String::with_capacity(text.len());
    let mut initial = true;
    for c in text.chars() {
        if c.is_alphanumeric() {
            if initial && hints == Hints::Initials {
                masked.push(c);
            } else {
                masked.extend(std::iter::repeat_n('•', c.len_utf16()));
            }
            initial = false;
        } else {
            initial |= c.is_whitespace();
            masked.push(c);
        }
    }
    masked
}

#[derive(Debug, Clone)]
pub struct Phrase {
    pub start: f64,
    pub end: f64,
    pub pass: u32,
    pub guide: bool,
    armed: bool,
    entered: bool,
    confirmed: bool,
}

impl Phrase {
    /// Resolve the visible line against the original sheet. Never create a
    /// sub-second loop from duplicate stamps or invent an end for live audio.
    pub fn new(
        sheet: &LrcDocument,
        first: usize,
        count: usize,
        duration: Option<f64>,
        guide: bool,
    ) -> Option<Self> {
        let duration = duration.filter(|d| d.is_finite() && *d > 0.0)?;
        if !sheet.has_timings || !matches!(count, 1 | 2 | 4) {
            return None;
        }
        let line = sheet.lines.get(first)?;
        if line.text.is_empty() {
            return None;
        }
        let start = line.stage_time_seconds;
        let end = sheet
            .lines
            .get(first + count)
            .map_or(duration, |line| line.stage_time_seconds.min(duration));
        (end - start >= 1.0).then_some(Self {
            start,
            end,
            pass: 1,
            guide,
            armed: false,
            entered: false,
            confirmed: false,
        })
    }

    pub fn guide_percent(&self) -> Option<u8> {
        self.guide.then_some(match self.pass {
            1 => 50,
            2 => 25,
            _ => 0,
        })
    }

    /// Wait for the pump to acknowledge both endpoints before counting.
    /// A seek to A at setup, a pause, or a repeated sample is not a pass.
    /// Once the owner changes either endpoint the caller must drop this phrase.
    pub fn observe(&mut self, points: AbLoopPoints, at: Option<f64>, playing: bool) -> bool {
        let matches = points.a.is_some_and(|a| (a - self.start).abs() < 0.002)
            && points.b.is_some_and(|b| (b - self.end).abs() < 0.002);
        if !matches {
            return !self.confirmed;
        }
        self.confirmed = true;
        if let Some(at) = at.filter(|at| at.is_finite() && playing) {
            let margin = ((self.end - self.start) * 0.4).min(1.0);
            if at >= self.start - 0.05 && at <= self.start + margin {
                if self.armed {
                    self.pass = self.pass.saturating_add(1);
                }
                self.entered = true;
                self.armed = false;
            } else if self.entered && at >= self.end - margin && at <= self.end + 0.05 {
                self.armed = true;
            }
        } else {
            self.armed = false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lrc::parse;

    #[test]
    fn alternating_duet_keeps_partner_words_and_utf16_offsets() {
        let coach = Practice {
            role: Role::A,
            hints: Hints::Initials,
            phrase: None,
        };
        let mut words = ["🎤שלום go 𐐀𐐀", "♪", "Your turn", "Моя строка"].map(String::from);
        let units = words[0].encode_utf16().count();
        let view = coach
            .project(words.iter_mut().enumerate().map(|(i, w)| (w, i == 1)))
            .unwrap();
        assert_eq!(words, ["🎤ש••• g• 𐐀••", "♪", "Your turn", "М•• с•••••"]);
        assert_eq!(words[0].encode_utf16().count(), units);
        assert_eq!(
            view.parts,
            [Some(Part::A), None, Some(Part::B), Some(Part::A)]
        );
    }

    #[test]
    fn phrase_respects_sung_lead_duration_gaps_and_duplicate_stamps() {
        let sheet = parse(Some(
            "[00:01.2]<00:01>Alpha\n[00:03]Beta\n[00:03]Gamma\n[00:05]\n[00:07]Last",
        ));
        let make = |first, count| Phrase::new(&sheet, first, count, Some(10.0), false);
        let p = make(0, 1).unwrap();
        assert_eq!((p.start, p.end), (1.0, 3.0));
        assert_eq!(make(4, 1).unwrap().end, 10.0);
        for (first, count) in [(0, 0), (0, 3), (1, 1), (3, 1), (usize::MAX, 4)] {
            assert!(make(first, count).is_none());
        }
        assert!(Phrase::new(&sheet, 0, 2, None, false).is_none());
    }

    #[test]
    fn real_clock_wraps_fade_hints_and_optional_vocals_without_changing_the_source() {
        let sheet = parse(Some("[00:01]Sing here\n[00:04]Answer"));
        let mut coach = Practice {
            role: Role::Solo,
            hints: Hints::Fade,
            phrase: Phrase::new(&sheet, 0, 1, Some(9.0), true),
        };
        let points = AbLoopPoints::new(Some(1.0), Some(4.0));
        let step = |p: &mut Practice, at, playing| {
            assert!(
                p.phrase
                    .as_mut()
                    .unwrap()
                    .observe(points, Some(at), playing)
            );
            let mut text = sheet.lines[0].text.clone();
            let view = p.project(std::iter::once((&mut text, false))).unwrap();
            (text, view.pass, view.guide_percent)
        };
        step(&mut coach, 3.9, true); // stale clock before the initial seek to A
        assert_eq!(
            step(&mut coach, 1.1, true),
            ("Sing here".to_owned(), Some(1), Some(50))
        );
        step(&mut coach, 3.7, true);
        step(&mut coach, 1.1, false);
        assert_eq!(step(&mut coach, 1.2, true).1, Some(1));
        step(&mut coach, 3.7, true);
        assert_eq!(
            step(&mut coach, 1.0, true),
            ("S••• h•••".to_owned(), Some(2), Some(25))
        );
        step(&mut coach, 3.9, true);
        step(&mut coach, 3.9, true); // stale clock before the initial seek to A
        assert_eq!(
            step(&mut coach, 1.1, true),
            ("•••• ••••".to_owned(), Some(3), Some(0))
        );
        assert_eq!(sheet.lines[0].text, "Sing here");
        assert!(
            !coach
                .phrase
                .as_mut()
                .unwrap()
                .observe(AbLoopPoints::default(), None, false)
        );
    }
}
