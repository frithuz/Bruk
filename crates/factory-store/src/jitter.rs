//! Timing jitter for stress runs (BRUK-252): small random pauses at the points where the UI
//! thread and the threads that work for it hand each other their results, so a race that a test
//! loses one run in a thousand loses often. They pause
//!
//! - a background job's answer before it's handed back to be applied ([`run_in_background`]);
//! - a worker's events before they're handed to the UI thread ([`ThreadChannelTx::send`] and
//!   `send_all`, which `forward_to_ui` sends a run's and a chat turn's events with);
//! - a run's end before it's saved, with the burst of events it came in.
//!
//! Built in only with the `testing` feature, which `factory-app`'s tests turn on, and then off
//! until a test process's environment asks for it: `BRUK_JITTER=1` with a seed of its own, which
//! it prints once it starts pausing, or `BRUK_JITTER_SEED=<seed>` with that one, to replay the
//! pauses of a run that failed. Each point draws its pauses from the seed in turn, so a seed gives
//! the same pauses at each point in the same order; which thread comes first still varies.
//! `BRUK_JITTER_MAX_MS` sets the longest pause (10 ms unless set). `pnpm test:stress` turns it
//! on.
//!
//! [`run_in_background`]: crate::jobs::run_in_background
//! [`ThreadChannelTx::send`]: crate::jobs::ThreadChannelTx::send

/// Where a pause goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Point {
    /// A background job's answer, before it's applied.
    JobAnswer,
    /// A worker's events, before they're handed to the UI thread.
    HandToUi,
    /// A run's end, before it's saved.
    RunEnd,
}

/// Pauses the thread it's called on, when jitter is on.
#[inline]
pub(crate) fn pause(point: Point) {
    #[cfg(feature = "testing")]
    if let Some(delay) = seeded::next_delay(point) {
        seeded::sleep(delay);
    }
    #[cfg(not(feature = "testing"))]
    let _ = point;
}

/// Pauses the task that awaits it on a thread of its own, when jitter is on, leaving the UI
/// thread free meanwhile. Off, it's ready at once.
pub(crate) async fn pause_off_thread(point: Point) {
    #[cfg(feature = "testing")]
    if let Some(delay) = seeded::next_delay(point) {
        let _ = crate::jobs::spawn_blocking_task(move || seeded::sleep(delay)).await;
    }
    #[cfg(not(feature = "testing"))]
    let _ = point;
}

#[cfg(any(test, feature = "testing"))]
mod seeded {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use super::Point;

    /// Turns jitter on with a seed of its own (any value but empty or `0`).
    pub(super) const ON_ENV: &str = "BRUK_JITTER";
    /// Turns jitter on with this seed, to replay a run's pauses.
    pub(super) const SEED_ENV: &str = "BRUK_JITTER_SEED";
    /// The longest pause, in milliseconds.
    pub(super) const MAX_MS_ENV: &str = "BRUK_JITTER_MAX_MS";
    const DEFAULT_MAX_MS: u64 = 10;

    /// Jitter, once on: its seed, its longest pause, and how many pauses each point has drawn.
    #[derive(Debug)]
    pub(super) struct Jitter {
        pub(super) seed: u64,
        pub(super) max: Duration,
        drawn: [AtomicU64; 3],
    }

    impl Jitter {
        pub(super) fn new(seed: u64, max: Duration) -> Self {
            Self {
                seed,
                max,
                drawn: Default::default(),
            }
        }

        /// The pause `point` takes next.
        pub(super) fn next(&self, point: Point) -> Duration {
            let index = point as usize;
            let n = self.drawn[index].fetch_add(1, Ordering::Relaxed);
            delay(self.seed, self.max, index as u64, n)
        }
    }

    /// The `n`th pause at the point numbered `point`, for `seed`: none half the time, so things
    /// also happen as fast as they can, and otherwise up to `max`.
    pub(super) fn delay(seed: u64, max: Duration, point: u64, n: u64) -> Duration {
        let draw = mix(mix(seed ^ mix(point)) ^ n);
        let max_micros = u64::try_from(max.as_micros()).unwrap_or(u64::MAX);
        if draw & 1 == 0 || max_micros == 0 {
            return Duration::ZERO;
        }
        Duration::from_micros((draw >> 1) % max_micros.saturating_add(1))
    }

    /// SplitMix64's step: spreads a number's bits over the whole word.
    fn mix(value: u64) -> u64 {
        let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Jitter as an environment asks for it (`var` reads one of its variables), with
    /// `fresh_seed` the seed it takes when none is given; `Err` says why a value can't be read.
    pub(super) fn from_env(
        var: impl Fn(&str) -> Option<String>,
        fresh_seed: impl FnOnce() -> u64,
    ) -> Result<Option<Jitter>, String> {
        let set = |name: &str| {
            var(name)
                .map(|value| value.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let seed = match set(SEED_ENV) {
            Some(seed) => seed
                .parse()
                .map_err(|_| format!("{SEED_ENV} isn't a whole number from 0 to 2^64: {seed}"))?,
            None if set(ON_ENV).is_some_and(|on| on != "0") => fresh_seed(),
            None => return Ok(None),
        };
        let max_ms = match set(MAX_MS_ENV) {
            Some(max) => max
                .parse()
                .map_err(|_| format!("{MAX_MS_ENV} isn't a whole number of milliseconds: {max}"))?,
            None => DEFAULT_MAX_MS,
        };
        Ok(Some(Jitter::new(seed, Duration::from_millis(max_ms))))
    }

    /// The pause `point` takes next, or `None` when jitter is off. The first time, it reads the
    /// environment, and once jitter is on, says so with its seed on stderr: a test's runner shows
    /// it with the output of a test that fails. A value it can't read stops the process, rather
    /// than replay or stress a run without the pauses asked for.
    #[cfg(feature = "testing")]
    pub(super) fn next_delay(point: Point) -> Option<Duration> {
        static JITTER: std::sync::OnceLock<Option<Jitter>> = std::sync::OnceLock::new();
        let jitter = JITTER.get_or_init(|| {
            let read = from_env(|name| std::env::var(name).ok(), fresh_seed);
            match read {
                Ok(Some(jitter)) => {
                    eprintln!(
                        "bruk jitter: pausing up to {} ms, seed {}; replay with {SEED_ENV}={}",
                        jitter.max.as_millis(),
                        jitter.seed,
                        jitter.seed
                    );
                    Some(jitter)
                }
                Ok(None) => None,
                Err(why) => {
                    eprintln!("bruk jitter: {why}");
                    std::process::abort();
                }
            }
        });
        jitter
            .as_ref()
            .map(|jitter| jitter.next(point))
            .filter(|delay| !delay.is_zero())
    }

    /// A seed of its own for each process, from the keys the standard library's hash maps take
    /// from the system's random numbers.
    #[cfg(feature = "testing")]
    fn fresh_seed() -> u64 {
        use std::hash::{BuildHasher, RandomState};
        RandomState::new().hash_one(std::process::id())
    }

    #[cfg(feature = "testing")]
    #[allow(
        clippy::disallowed_methods,
        reason = "jitter is a pause in real time, there to change which thread comes first"
    )]
    pub(super) fn sleep(delay: Duration) {
        std::thread::sleep(delay);
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use super::Point;
    use super::seeded::{Jitter, MAX_MS_ENV, ON_ENV, SEED_ENV, delay, from_env};

    fn env(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        move |name| vars.get(name).cloned()
    }

    #[test]
    fn jitter_is_off_unless_the_environment_asks_for_it() {
        for vars in [
            &[][..],
            &[(ON_ENV, "")],
            &[(ON_ENV, "0")],
            &[(MAX_MS_ENV, "5")],
        ] {
            let jitter = from_env(env(vars), || unreachable!("no seed is needed")).unwrap();
            assert!(jitter.is_none(), "{vars:?}");
        }
    }

    #[test]
    fn jitter_takes_a_fresh_seed_or_the_one_it_is_given() {
        let on = from_env(env(&[(ON_ENV, "1")]), || 42).unwrap().unwrap();
        assert_eq!((on.seed, on.max), (42, Duration::from_millis(10)));
        let given = from_env(env(&[(SEED_ENV, " 7 "), (MAX_MS_ENV, "3")]), || 42)
            .unwrap()
            .unwrap();
        assert_eq!((given.seed, given.max), (7, Duration::from_millis(3)));
    }

    #[test]
    fn values_it_cant_read_say_so() {
        let err = from_env(env(&[(SEED_ENV, "abc")]), || 0).unwrap_err();
        assert!(err.contains("BRUK_JITTER_SEED"), "{err}");
        let err = from_env(env(&[(ON_ENV, "1"), (MAX_MS_ENV, "-1")]), || 0).unwrap_err();
        assert!(err.contains("BRUK_JITTER_MAX_MS"), "{err}");
    }

    #[test]
    fn a_seed_gives_the_same_pauses_at_each_point_in_turn() {
        let max = Duration::from_millis(10);
        let draws =
            |jitter: &Jitter, point| (0..64).map(|_| jitter.next(point)).collect::<Vec<_>>();
        let (first, again) = (Jitter::new(9, max), Jitter::new(9, max));
        // Drawn in another order at the other points, each point's pauses stay the same.
        let first_answers = draws(&first, Point::JobAnswer);
        let _ = draws(&again, Point::RunEnd);
        assert_eq!(draws(&again, Point::JobAnswer), first_answers);
        assert_ne!(
            draws(&Jitter::new(10, max), Point::JobAnswer),
            first_answers
        );
        assert_ne!(draws(&first, Point::HandToUi), first_answers);
    }

    #[test]
    fn pauses_are_none_about_half_the_time_and_never_longer_than_the_longest() {
        let max = Duration::from_millis(10);
        let pauses: Vec<Duration> = (0..2000).map(|n| delay(3, max, 0, n)).collect();
        assert!(pauses.iter().all(|pause| *pause <= max));
        let none = pauses.iter().filter(|pause| pause.is_zero()).count();
        assert!((800..1200).contains(&none), "{none} of 2000 were none");
        let longest = pauses.iter().max().unwrap();
        assert!(*longest > Duration::from_millis(9), "{longest:?}");
        assert_eq!(delay(3, Duration::ZERO, 0, 1), Duration::ZERO);
    }
}
