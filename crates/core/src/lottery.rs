//! `laravel::lottery`, which the `laravel-rust` package documents.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use crate::context::{Context, Internals};

/// Odds of `wins` in `out_of`. `Lottery { wins: 2, out_of: 100 }`, or `Lottery::odds(2, 100)`, is
/// 2 in 100. Odds of zero wins, or out of zero, never win. Odds whose `wins` is at least `out_of`
/// always win.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lottery {
    /// The draws that win.
    pub wins: u32,
    /// Out of how many.
    pub out_of: u32,
}

impl Lottery {
    /// Odds of `wins` in `out_of`.
    #[must_use]
    pub const fn odds(wins: u32, out_of: u32) -> Self {
        Self { wins, out_of }
    }

    /// Whether this draw wins. In an application whose test decided the results, it's the next
    /// decided result. Otherwise it's random, with these odds.
    #[must_use]
    pub fn draw(self) -> bool {
        Context::current()
            .and_then(|context| context.lottery_draws().next())
            .unwrap_or_else(|| self.random(getrandom::u32))
    }

    fn random(self, mut sample: impl FnMut() -> Result<u32, getrandom::Error>) -> bool {
        if self.out_of == 0 {
            return false;
        }

        // Only complete runs of `out_of` give every remainder the same chance.
        let range = u64::from(u32::MAX) + 1;
        let limit = range - range % u64::from(self.out_of);
        while let Ok(number) = sample() {
            if u64::from(number) < limit {
                return number % self.out_of < self.wins;
            }
        }
        false
    }

    /// Make every draw in the application win, whatever its odds, until
    /// [`determine_results_normally`](Self::determine_results_normally). Meant for tests, where each
    /// test gets an application of its own.
    ///
    /// ```no_run
    /// use laravel::lottery::Lottery;
    ///
    /// # async fn test(app: laravel::Application) {
    /// app.scope(async || Lottery::always_win()).await;
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    #[track_caller]
    pub fn always_win() {
        Self::decide("laravel::lottery::Lottery::always_win()", Results::Always(true));
    }

    /// Make every draw in the application lose, whatever its odds, until
    /// [`determine_results_normally`](Self::determine_results_normally).
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    #[track_caller]
    pub fn always_lose() {
        Self::decide("laravel::lottery::Lottery::always_lose()", Results::Always(false));
    }

    /// Decide the application's next draws, in order. Once they run out, draws are random again.
    ///
    /// ```no_run
    /// use laravel::lottery::Lottery;
    ///
    /// # async fn test(app: laravel::Application) {
    /// app.scope(async || Lottery::fix([true, false, true])).await;
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    #[track_caller]
    pub fn fix(results: impl IntoIterator<Item = bool>) {
        Self::decide(
            "laravel::lottery::Lottery::fix()",
            Results::Fixed(results.into_iter().collect()),
        );
    }

    /// Make the application's draws random again.
    ///
    /// # Panics
    ///
    /// Panics outside the application.
    #[track_caller]
    pub fn determine_results_normally() {
        Self::decide(
            "laravel::lottery::Lottery::determine_results_normally()",
            Results::Random,
        );
    }

    #[track_caller]
    fn decide(helper: &str, results: Results) {
        *Context::expect(helper)
            .lottery_draws()
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = results;
    }
}

/// How one application's draws are decided.
#[derive(Debug, Default)]
pub struct Draws(Mutex<Results>);

#[derive(Debug, Default)]
enum Results {
    #[default]
    Random,
    Always(bool),
    Fixed(VecDeque<bool>),
}

impl Draws {
    /// The next decided result, or `None` when the draw is random.
    fn next(&self) -> Option<bool> {
        match &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Results::Random => None,
            Results::Always(wins) => Some(*wins),
            Results::Fixed(results) => results.pop_front(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Lottery;

    #[test]
    fn draws_skip_the_incomplete_range_before_applying_the_odds() {
        let lottery = Lottery::odds(1_000_000_000, 3_000_000_000);
        let mut numbers = [3_000_000_000, u32::MAX, 1_000_000_000, 999_999_999].into_iter();
        let mut sample = || Ok(numbers.next().unwrap());

        assert!(!lottery.random(&mut sample));
        assert!(lottery.random(&mut sample));
        assert_eq!(numbers.next(), None);
    }
}
