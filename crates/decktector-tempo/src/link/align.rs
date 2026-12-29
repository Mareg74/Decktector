//! When to move the session's bar onto the deck's.

use decktector_core::model::DeckId;

/// Beats in a bar, and the quantum of the session.
pub(super) const BEATS_PER_BAR: f64 = 4.0;

/// How far off a beat may be, in beats: 23 ms at 128 BPM.
const TOLERANCE: f64 = 0.05;

/// How many beats in a row must be off before the bar is moved, so that one
/// late packet does not shake every app of the session.
const OFF_BEATS_TO_REALIGN: u8 = 2;

/// Where in the bar beat `beat_in_measure` (1-4) falls, from 0 to 3. `None`
/// for a beat that has no place in a bar.
pub(super) fn beat_phase(beat_in_measure: u8) -> Option<f64> {
    (1..=4)
        .contains(&beat_in_measure)
        .then(|| f64::from(beat_in_measure - 1))
}

/// How far ahead of `expected` the phase `actual` is, the short way round
/// the bar: in `[-2, 2)`.
pub(super) fn phase_error(actual: f64, expected: f64) -> f64 {
    let half_bar = BEATS_PER_BAR / 2.0;
    (actual - expected + half_bar).rem_euclid(BEATS_PER_BAR) - half_bar
}

/// Decides when the session is off the source deck's beats for good.
#[derive(Debug, Default)]
pub(super) struct BeatAligner {
    /// The deck whose beats are counted.
    deck: Option<DeckId>,
    /// Its last beats in a row that were off.
    off_beats: u8,
}

impl BeatAligner {
    /// Says which deck the coming beats are from. Another one than before
    /// starts over; the same one, even back from a while without any source,
    /// changes nothing.
    pub fn follow(&mut self, deck_id: DeckId) {
        if self.deck != Some(deck_id) {
            *self = Self {
                deck: Some(deck_id),
                off_beats: 0,
            };
        }
    }

    /// Takes in how far off a beat was. `true` when the bar must be moved.
    pub fn is_off(&mut self, phase_error: f64) -> bool {
        if phase_error.abs() <= TOLERANCE {
            self.off_beats = 0;
            return false;
        }
        self.off_beats += 1;
        if self.off_beats < OFF_BEATS_TO_REALIGN {
            return false;
        }
        self.off_beats = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn following(deck_id: DeckId) -> BeatAligner {
        let mut aligner = BeatAligner::default();
        aligner.follow(deck_id);
        aligner
    }

    #[test]
    fn the_first_beat_is_at_the_start_of_the_bar() {
        assert_eq!(beat_phase(1), Some(0.0));
        assert_eq!(beat_phase(4), Some(3.0));
    }

    #[test]
    fn a_beat_outside_the_bar_has_no_phase() {
        assert_eq!(beat_phase(0), None);
        assert_eq!(beat_phase(5), None);
    }

    #[test]
    fn the_phase_error_takes_the_short_way_round() {
        for (actual, expected, error) in [
            (3.9, 0.0, -0.1),
            (0.1, 0.0, 0.1),
            (0.1, 3.0, 1.1),
            (1.0, 1.0, 0.0),
            (2.0, 0.0, -2.0),
            (0.0, 2.0, -2.0),
            (1.99, 0.0, 1.99),
            // Link may say 4 for the very end of a bar.
            (4.0, 0.0, 0.0),
        ] {
            let found = phase_error(actual, expected);
            assert!(
                (found - error).abs() < 1e-9,
                "{actual} against {expected}: {found}"
            );
        }
    }

    #[test]
    fn two_off_beats_in_a_row_realign() {
        let mut aligner = following(1);

        assert!(!aligner.is_off(-0.06));
        assert!(aligner.is_off(0.06));
        // Starts over once moved.
        assert!(!aligner.is_off(0.06));
    }

    #[test]
    fn one_late_beat_changes_nothing() {
        let mut aligner = following(1);

        for error in [0.0, 0.3, 0.0, 0.3, 0.05, 0.3] {
            assert!(!aligner.is_off(error), "{error}");
        }
    }

    #[test]
    fn another_deck_starts_over() {
        let mut aligner = following(1);
        assert!(!aligner.is_off(0.5));

        aligner.follow(2);

        assert!(!aligner.is_off(0.5));
        assert!(aligner.is_off(0.5));
    }

    #[test]
    fn the_same_deck_again_does_not_start_over() {
        let mut aligner = following(1);
        assert!(!aligner.is_off(0.5));

        aligner.follow(1);

        assert!(aligner.is_off(0.5));
    }
}
