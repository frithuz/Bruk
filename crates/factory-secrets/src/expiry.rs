//! Expiry dates: the day a secret's value stops working, as people record it when they add or
//! update the secret, and how near that day is (BRUK-203). A date has no time of day: a secret
//! counts as expired from the start of its date, local time.

use chrono::{Local, NaiveDate};

/// How many days ahead an expiry date counts as soon: rows and pickers warn from then on.
pub const EXPIRES_SOON_DAYS: i64 = 14;

/// Where a secret stands against its expiry date on a given day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiryState {
    /// It has no expiry date.
    None,
    /// It expires more than [`EXPIRES_SOON_DAYS`] days from the day.
    Later(NaiveDate),
    /// It expires in `days_left` days, 1 to [`EXPIRES_SOON_DAYS`].
    Soon { on: NaiveDate, days_left: i64 },
    /// Its date is the day or has passed.
    Expired(NaiveDate),
}

impl ExpiryState {
    /// The state of a secret that expires on `expires_on`, on `today`.
    pub fn of(expires_on: Option<NaiveDate>, today: NaiveDate) -> Self {
        let Some(on) = expires_on else {
            return Self::None;
        };
        let days_left = (on - today).num_days();
        if days_left <= 0 {
            Self::Expired(on)
        } else if days_left <= EXPIRES_SOON_DAYS {
            Self::Soon { on, days_left }
        } else {
            Self::Later(on)
        }
    }

    /// The expiry date, if there is one.
    pub fn date(self) -> Option<NaiveDate> {
        match self {
            Self::None => None,
            Self::Later(on) | Self::Soon { on, .. } | Self::Expired(on) => Some(on),
        }
    }

    /// Whether the secret has expired.
    pub fn is_expired(self) -> bool {
        matches!(self, Self::Expired(_))
    }

    /// Whether the secret expires soon, and hasn't yet.
    pub fn is_soon(self) -> bool {
        matches!(self, Self::Soon { .. })
    }

    /// What a secret's row says about it, with the date: "Expires Mar 3, 2027", "Expires in 5
    /// days · Mar 3, 2027", "Expires tomorrow · Mar 3, 2027" or "Expired · Mar 3, 2027".
    /// `None` without a date.
    pub fn label(self) -> Option<String> {
        let date = format_expiry_date(self.date()?);
        match self {
            Self::None => None,
            Self::Later(_) => Some(format!("Expires {date}")),
            Self::Soon { .. } | Self::Expired(_) => {
                Some(format!("{} \u{b7} {date}", self.notice()?))
            }
        }
    }

    /// What a picker says beside a secret's name: "Expires in 5 days", "Expires tomorrow" or
    /// "Expired"; `None` for a secret with no date or one that expires later.
    pub fn notice(self) -> Option<String> {
        match self {
            Self::None | Self::Later(_) => None,
            Self::Soon { days_left: 1, .. } => Some("Expires tomorrow".to_owned()),
            Self::Soon { days_left, .. } => Some(format!("Expires in {days_left} days")),
            Self::Expired(_) => Some("Expired".to_owned()),
        }
    }
}

/// Today, on this Mac's clock and in its time zone: the day expiry dates are judged on.
pub fn local_today() -> NaiveDate {
    Local::now().date_naive()
}

/// An expiry date as rows show it: "Mar 3, 2027".
pub fn format_expiry_date(date: NaiveDate) -> String {
    date.format("%b %-d, %Y").to_string()
}

/// An expiry date as its field shows and takes it: `2027-03-03`, or empty for none.
pub fn expiry_date_input(date: Option<NaiveDate>) -> String {
    date.map(|date| date.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Reads an expiry date typed as `YYYY-MM-DD`; an empty field is no expiry date.
pub fn parse_expiry_date(input: &str) -> Result<Option<NaiveDate>, String> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    NaiveDate::parse_from_str(input, "%Y-%m-%d")
        .map(Some)
        .map_err(|_| {
            format!(
                "'{input}' isn't a date: enter the expiry date as YYYY-MM-DD, or leave it empty."
            )
        })
}

/// Saves an `Option<NaiveDate>` as `"2027-03-03"` (`#[serde(with)]`).
pub(crate) mod serde_date {
    use chrono::NaiveDate;
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub(crate) fn serialize<S: Serializer>(
        date: &Option<NaiveDate>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match date {
            Some(date) => serializer.serialize_str(&date.format("%Y-%m-%d").to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<NaiveDate>, D::Error> {
        Option::<String>::deserialize(deserializer)?
            .map(|raw| NaiveDate::parse_from_str(&raw, "%Y-%m-%d").map_err(D::Error::custom))
            .transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    #[test]
    fn a_secret_without_a_date_never_expires() {
        let state = ExpiryState::of(None, day(2026, 12, 8));
        assert_eq!(state, ExpiryState::None);
        assert_eq!(state.label(), None);
        assert_eq!(state.notice(), None);
        assert!(!state.is_expired() && !state.is_soon());
    }

    #[test]
    fn a_date_more_than_two_weeks_away_is_shown_without_a_warning() {
        let today = day(2026, 12, 8);
        let state = ExpiryState::of(Some(day(2027, 3, 3)), today);
        assert_eq!(state, ExpiryState::Later(day(2027, 3, 3)));
        assert_eq!(state.label().as_deref(), Some("Expires Mar 3, 2027"));
        assert_eq!(state.notice(), None);
        // Fifteen days out is still later.
        assert!(matches!(
            ExpiryState::of(Some(day(2026, 12, 23)), today),
            ExpiryState::Later(_)
        ));
    }

    #[test]
    fn a_date_fourteen_days_away_or_less_is_soon() {
        let today = day(2026, 12, 8);
        let fourteen = ExpiryState::of(Some(day(2026, 12, 22)), today);
        assert_eq!(
            fourteen,
            ExpiryState::Soon {
                on: day(2026, 12, 22),
                days_left: 14
            }
        );
        assert_eq!(fourteen.notice().as_deref(), Some("Expires in 14 days"));
        assert_eq!(
            fourteen.label().as_deref(),
            Some("Expires in 14 days \u{b7} Dec 22, 2026")
        );
        let tomorrow = ExpiryState::of(Some(day(2026, 12, 9)), today);
        assert!(tomorrow.is_soon());
        assert_eq!(tomorrow.notice().as_deref(), Some("Expires tomorrow"));
    }

    #[test]
    fn a_secret_is_expired_from_the_start_of_its_date() {
        let today = day(2026, 12, 8);
        let on_the_day = ExpiryState::of(Some(today), today);
        assert_eq!(on_the_day, ExpiryState::Expired(today));
        assert_eq!(on_the_day.notice().as_deref(), Some("Expired"));
        assert_eq!(
            on_the_day.label().as_deref(),
            Some("Expired \u{b7} Dec 8, 2026")
        );
        let passed = ExpiryState::of(Some(day(2025, 1, 31)), today);
        assert!(passed.is_expired());
        assert_eq!(passed.date(), Some(day(2025, 1, 31)));
    }

    #[test]
    fn expiry_dates_are_typed_as_iso_dates() {
        assert_eq!(parse_expiry_date(""), Ok(None));
        assert_eq!(parse_expiry_date("  "), Ok(None));
        assert_eq!(parse_expiry_date(" 2027-03-03 "), Ok(Some(day(2027, 3, 3))));
        assert!(parse_expiry_date("2027-02-30").is_err());
        assert!(parse_expiry_date("03/03/2027").is_err());
        assert_eq!(expiry_date_input(Some(day(2027, 3, 3))), "2027-03-03");
        assert_eq!(expiry_date_input(None), "");
    }
}
