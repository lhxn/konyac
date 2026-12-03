//! Pure deterministic FSRS-5 spaced repetition engine (`fsrs5-v1`).

use crate::model::{RatingPreview, RatingPreviews, ReviewPhase, ReviewRating, ReviewState};

pub const SCHEDULER_POLICY_VERSION: &str = "fsrs5-v1";
pub const DESIRED_RETENTION: f64 = 0.90;
pub const LEARNING_STEP_MS: i64 = 10 * 60 * 1000;
pub const RELEARNING_STEP_MS: i64 = 10 * 60 * 1000;
pub const MAX_INTERVAL_DAYS: f64 = 36_500.0;

/// Official FSRS-5 default 19 parameters (w0..=w18).
pub const FSRS5_DEFAULT_WEIGHTS: [f64; 19] = [
    0.40255, 1.18385, 3.173, 15.69105, 7.1949, 0.5345, 1.4604, 0.0046, 1.54575, 0.1192, 1.01925,
    1.9395, 0.11, 0.29605, 2.2698, 0.2315, 2.9898, 0.51655, 0.6621,
];

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const FSRS_FACTOR: f64 = 19.0 / 81.0;
const FSRS_DECAY: f64 = -0.5;
const MIN_STABILITY_DAYS: f64 = 0.01;

#[derive(Debug, Clone, PartialEq)]
pub struct NextReviewResult {
    pub next_state: ReviewState,
    pub next_due_at: i64,
    pub interval_days: u32,
}

pub fn unscheduled_review_state() -> ReviewState {
    ReviewState {
        algorithm: "fsrs".to_owned(),
        state: ReviewPhase::Unscheduled,
        due_at: None,
        stability: 0.0,
        difficulty: 0.0,
        reps: 0,
        lapses: 0,
        last_reviewed_at: None,
    }
}

pub fn initial_new_review_state(now_ms: i64) -> ReviewState {
    ReviewState {
        state: ReviewPhase::New,
        due_at: Some(now_ms),
        ..unscheduled_review_state()
    }
}

pub fn schedule_review(
    current: &ReviewState,
    rating: ReviewRating,
    now_ms: i64,
) -> Result<NextReviewResult, String> {
    use ReviewPhase::*;

    if current.state == Unscheduled {
        return Err("Cannot schedule an unscheduled review".to_owned());
    }

    let (stability, difficulty) = next_memory(current, rating, now_ms);
    let (state, interval_days, delay_ms) = match (current.state, rating) {
        (New | Learning, ReviewRating::Again) => (Learning, 0, LEARNING_STEP_MS),
        (Review | Relearning, ReviewRating::Again) => (Relearning, 0, RELEARNING_STEP_MS),
        _ => {
            let days = next_interval(stability);
            (Review, days, i64::from(days) * DAY_MS)
        }
    };
    let is_lapse = current.state == Review && rating == ReviewRating::Again;
    let next_due_at = now_ms.saturating_add(delay_ms);
    Ok(NextReviewResult {
        next_state: ReviewState {
            algorithm: "fsrs".to_owned(),
            state,
            due_at: Some(next_due_at),
            stability,
            difficulty,
            reps: current.reps.saturating_add(1),
            lapses: current.lapses.saturating_add(u32::from(is_lapse)),
            last_reviewed_at: Some(now_ms),
        },
        next_due_at,
        interval_days,
    })
}

pub fn preview_all_ratings(current: &ReviewState, now_ms: i64) -> Result<RatingPreviews, String> {
    let preview = |rating| {
        schedule_review(current, rating, now_ms).map(|result| RatingPreview {
            rating,
            next_state: result.next_state.state,
            next_due_at: result.next_due_at,
            interval_days: result.interval_days,
        })
    };
    Ok(RatingPreviews {
        again: preview(ReviewRating::Again)?,
        hard: preview(ReviewRating::Hard)?,
        good: preview(ReviewRating::Good)?,
        easy: preview(ReviewRating::Easy)?,
    })
}

fn next_memory(current: &ReviewState, rating: ReviewRating, now_ms: i64) -> (f64, f64) {
    let w = &FSRS5_DEFAULT_WEIGHTS;
    let grade = rating.fsrs_grade();
    if current.state == ReviewPhase::New {
        return (
            w[usize::from(grade - 1)],
            initial_difficulty(grade).clamp(1.0, 10.0),
        );
    }

    let last_reviewed_at = current.last_reviewed_at.unwrap_or(now_ms);
    let elapsed_ms = (i128::from(now_ms) - i128::from(last_reviewed_at)).max(0);
    let elapsed_days = elapsed_ms as f64 / DAY_MS as f64;
    let stability = current.stability.max(MIN_STABILITY_DAYS);
    let difficulty = current.difficulty.clamp(1.0, 10.0);
    let delta = -w[6] * (f64::from(grade) - 3.0);
    let damped_difficulty = difficulty + delta * (10.0 - difficulty) / 9.0;
    let next_difficulty = w[7] * initial_difficulty(4) + (1.0 - w[7]) * damped_difficulty;
    (
        next_stability(stability, difficulty, rating, elapsed_days)
            .clamp(MIN_STABILITY_DAYS, MAX_INTERVAL_DAYS),
        next_difficulty.clamp(1.0, 10.0),
    )
}

fn initial_difficulty(grade: u8) -> f64 {
    let w = &FSRS5_DEFAULT_WEIGHTS;
    w[4] - (w[5] * f64::from(grade - 1)).exp() + 1.0
}

fn next_stability(stability: f64, difficulty: f64, rating: ReviewRating, elapsed_days: f64) -> f64 {
    let w = &FSRS5_DEFAULT_WEIGHTS;
    if elapsed_days < 1.0 {
        let grade = f64::from(rating.fsrs_grade());
        return stability * (w[17] * (grade - 3.0 + w[18])).exp();
    }

    let recall_loss = 1.0 - retrievability(elapsed_days, stability);
    let recall_multiplier = match rating {
        ReviewRating::Again => {
            let after_lapse = w[11]
                * difficulty.powf(-w[12])
                * ((stability + 1.0).powf(w[13]) - 1.0)
                * (w[14] * recall_loss).exp();
            // Reserve the stability gain from the subsequent same-day Good.
            return after_lapse.min(stability / (w[17] * w[18]).exp());
        }
        ReviewRating::Hard => w[15],
        ReviewRating::Good => 1.0,
        ReviewRating::Easy => w[16],
    };
    let gain = w[8].exp()
        * (11.0 - difficulty)
        * stability.powf(-w[9])
        * (w[10] * recall_loss).exp_m1()
        * recall_multiplier;
    stability * (1.0 + gain)
}

fn retrievability(elapsed_days: f64, stability: f64) -> f64 {
    (1.0 + FSRS_FACTOR * elapsed_days / stability).powf(FSRS_DECAY)
}

fn next_interval(stability: f64) -> u32 {
    (stability / FSRS_FACTOR * (DESIRED_RETENTION.powf(1.0 / FSRS_DECAY) - 1.0))
        .round()
        .clamp(1.0, MAX_INTERVAL_DAYS) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use ReviewPhase::{Learning, New, Relearning, Review, Unscheduled};
    use ReviewRating::{Again, Easy, Good, Hard};

    const NOW: i64 = 1_700_000_000_000;
    const RATINGS: [ReviewRating; 4] = [Again, Hard, Good, Easy];

    fn review_card() -> ReviewState {
        ReviewState {
            state: Review,
            due_at: Some(NOW + 10 * DAY_MS),
            stability: 10.0,
            difficulty: 5.0,
            reps: 6,
            lapses: 2,
            last_reviewed_at: Some(NOW),
            ..unscheduled_review_state()
        }
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    #[test]
    fn initializes_states_and_rejects_unscheduled_reviews() {
        let unscheduled = unscheduled_review_state();
        assert_eq!(
            unscheduled,
            ReviewState {
                algorithm: "fsrs".to_owned(),
                state: Unscheduled,
                due_at: None,
                stability: 0.0,
                difficulty: 0.0,
                reps: 0,
                lapses: 0,
                last_reviewed_at: None,
            }
        );
        for rating in RATINGS {
            assert!(schedule_review(&unscheduled, rating, NOW).is_err());
        }
        assert!(preview_all_ratings(&unscheduled, NOW).is_err());
        assert_eq!(
            initial_new_review_state(NOW),
            ReviewState {
                state: New,
                due_at: Some(NOW),
                ..unscheduled
            }
        );
    }

    #[test]
    fn retention_curve_and_interval_use_fsrs5_constants() {
        assert_close(retrievability(0.0, 10.0), 1.0);
        assert_close(retrievability(10.0, 10.0), 0.90);
        assert_close(retrievability(20.0, 10.0), 0.825028647325);
        assert_eq!(next_interval(0.01), 1);
        assert_eq!(next_interval(3.4), 3);
        assert_eq!(next_interval(3.6), 4);
        assert_eq!(next_interval(MAX_INTERVAL_DAYS * 2.0), 36_500);
    }

    #[test]
    fn first_review_initializes_memory_and_sets_due_date_for_each_rating() {
        let current = initial_new_review_state(NOW);
        let expected = [
            (Again, Learning, 0.40255, 7.1949, 0, 600_000),
            (Hard, Review, 1.18385, 6.488305268471, 1, DAY_MS),
            (Good, Review, 3.173, 5.282434422319, 3, 3 * DAY_MS),
            (Easy, Review, 15.69105, 3.224501589371, 16, 16 * DAY_MS),
        ];
        for (rating, phase, stability, difficulty, days, delay_ms) in expected {
            let result = schedule_review(&current, rating, NOW).unwrap();
            let next = result.next_state;
            assert_eq!(next.algorithm, "fsrs");
            assert_eq!(next.state, phase);
            assert_close(next.stability, stability);
            assert_close(next.difficulty, difficulty);
            assert_eq!(result.interval_days, days);
            assert_eq!(result.next_due_at, NOW + delay_ms);
            assert_eq!(next.due_at, Some(result.next_due_at));
            assert_eq!(next.last_reviewed_at, Some(NOW));
            assert_eq!(next.reps, 1);
            assert_eq!(next.lapses, 0);
        }
    }

    #[test]
    fn learning_repeats_again_and_graduates_on_every_passing_rating() {
        let new = initial_new_review_state(NOW);
        let first = schedule_review(&new, Again, NOW).unwrap();
        let step_at = first.next_due_at;
        let repeated = schedule_review(&first.next_state, Again, step_at).unwrap();
        assert_eq!(repeated.next_state.state, Learning);
        assert_eq!(repeated.interval_days, 0);
        assert_eq!(repeated.next_due_at, step_at + LEARNING_STEP_MS);
        assert_eq!(repeated.next_state.reps, 2);
        assert_eq!(repeated.next_state.lapses, 0);
        assert!(repeated.next_state.stability < first.next_state.stability);
        for rating in [Hard, Good, Easy] {
            let graduated = schedule_review(&first.next_state, rating, step_at).unwrap();
            assert_eq!(graduated.next_state.state, Review);
            assert_eq!(graduated.interval_days, 1);
            assert_eq!(graduated.next_due_at, step_at + DAY_MS);
        }
    }

    #[test]
    fn same_day_memory_formula_applies_until_one_full_day() {
        let current = review_card();
        let expected = [
            (Again, 5.010285241935, 6.607035107311, 0),
            (Hard, 8.398413743809, 5.799433907311, 8),
            (Good, 14.077712147375, 4.991832707311, 14),
            (Easy, 23.597548936005, 4.184231507311, 24),
        ];
        for (rating, stability, difficulty, days) in expected {
            let result = schedule_review(&current, rating, NOW + DAY_MS - 1).unwrap();
            assert_close(result.next_state.stability, stability);
            assert_close(result.next_state.difficulty, difficulty);
            assert_eq!(result.interval_days, days);
        }
        let next_day = schedule_review(&current, Good, NOW + DAY_MS).unwrap();
        assert_close(next_day.next_state.stability, 12.527989943727);
        assert_eq!(next_day.interval_days, 13);
    }

    #[test]
    fn elapsed_day_recall_applies_hard_penalty_and_easy_bonus() {
        let current = review_card();
        let expected = [
            (Hard, 15.313912114253, 15),
            (Good, 32.954263992452, 33),
            (Easy, 78.628658484634, 79),
        ];
        for (rating, stability, days) in expected {
            let result = schedule_review(&current, rating, NOW + 10 * DAY_MS).unwrap();
            assert_close(result.next_state.stability, stability);
            assert_eq!(result.interval_days, days);
        }
    }

    #[test]
    fn review_again_records_one_lapse_and_enters_relearning() {
        let current = review_card();
        let reviewed_at = NOW + 10 * DAY_MS;
        let lapsed = schedule_review(&current, Again, reviewed_at).unwrap();
        assert_eq!(lapsed.next_state.state, Relearning);
        assert_eq!(lapsed.interval_days, 0);
        assert_eq!(lapsed.next_due_at, reviewed_at + RELEARNING_STEP_MS);
        assert_eq!(lapsed.next_state.reps, 7);
        assert_eq!(lapsed.next_state.lapses, 3);
        assert_close(lapsed.next_state.stability, 2.107696257678);
        assert_close(lapsed.next_state.difficulty, 6.607035107311);

        let step_at = lapsed.next_due_at;
        let repeated = schedule_review(&lapsed.next_state, Again, step_at).unwrap();
        assert_eq!(repeated.next_state.state, Relearning);
        assert_eq!(repeated.interval_days, 0);
        assert_eq!(repeated.next_due_at, step_at + RELEARNING_STEP_MS);
        assert_eq!(repeated.next_state.reps, 8);
        assert_eq!(repeated.next_state.lapses, 3);
        assert!(repeated.next_state.stability < lapsed.next_state.stability);

        for (rating, days) in [(Hard, 2), (Good, 3), (Easy, 5)] {
            let graduated = schedule_review(&lapsed.next_state, rating, step_at).unwrap();
            assert_eq!(graduated.next_state.state, Review);
            assert_eq!(graduated.interval_days, days);
            assert_eq!(graduated.next_due_at, step_at + i64::from(days) * DAY_MS);
            assert_eq!(graduated.next_state.lapses, 3);
        }
    }

    #[test]
    fn post_lapse_stability_reserves_the_same_day_good_gain() {
        let mut current = review_card();
        current.stability = 0.5;
        let lapsed = schedule_review(&current, Again, NOW + 100 * DAY_MS).unwrap();
        assert_close(lapsed.next_state.stability, 0.355171347990);
        let graduated = schedule_review(&lapsed.next_state, Good, lapsed.next_due_at).unwrap();
        assert_close(graduated.next_state.stability, current.stability);
    }

    #[test]
    fn clock_rollback_uses_zero_elapsed_time() {
        let current = review_card();
        let on_time = schedule_review(&current, Good, NOW).unwrap();
        for rolled_back_at in [NOW - DAY_MS, i64::MIN] {
            let rolled_back = schedule_review(&current, Good, rolled_back_at).unwrap();
            assert_eq!(
                rolled_back.next_state.stability,
                on_time.next_state.stability
            );
            assert_eq!(
                rolled_back.next_state.difficulty,
                on_time.next_state.difficulty
            );
            assert_eq!(rolled_back.interval_days, on_time.interval_days);
            assert_eq!(
                rolled_back.next_state.last_reviewed_at,
                Some(rolled_back_at)
            );
            assert_eq!(
                rolled_back.next_due_at,
                rolled_back_at + i64::from(on_time.interval_days) * DAY_MS,
            );
        }
    }

    #[test]
    fn previews_match_scheduling_and_intervals_are_monotonic() {
        let new = initial_new_review_state(NOW);
        let learning = schedule_review(&new, Again, NOW).unwrap().next_state;
        let review = review_card();
        let relearning = schedule_review(&review, Again, NOW).unwrap().next_state;
        for current in [&new, &learning, &review, &relearning] {
            for now_ms in [NOW, NOW + DAY_MS, NOW + 30 * DAY_MS] {
                let previews = preview_all_ratings(current, now_ms).unwrap();
                let previews = [previews.again, previews.hard, previews.good, previews.easy];
                for (rating, preview) in RATINGS.into_iter().zip(&previews) {
                    let scheduled = schedule_review(current, rating, now_ms).unwrap();
                    assert_eq!(preview.rating, rating);
                    assert_eq!(preview.next_state, scheduled.next_state.state);
                    assert_eq!(preview.next_due_at, scheduled.next_due_at);
                    assert_eq!(preview.interval_days, scheduled.interval_days);
                    assert_eq!(schedule_review(current, rating, now_ms).unwrap(), scheduled);
                }
                for pair in previews.windows(2) {
                    assert!(pair[0].interval_days <= pair[1].interval_days);
                    assert!(pair[0].next_due_at <= pair[1].next_due_at);
                }
            }
        }
    }
}
