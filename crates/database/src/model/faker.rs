//! Fake data for factories, such as names, email addresses, text, numbers, and times.

use std::collections::{HashMap, HashSet};
use std::ops::{Bound, RangeBounds};
use std::sync::{Arc, Mutex, PoisonError};

use fake::Fake;
use fake::faker::address::en::{BuildingNumber, CityName, StreetName};
use fake::faker::company::en::CompanyName;
use fake::faker::internet::en::{DomainSuffix, SafeEmail, Username};
use fake::faker::lorem::en::{Paragraph, Sentence, Word};
use fake::faker::name::en::{FirstName, LastName, Name};
use fake::faker::phone_number::en::PhoneNumber;

use crate::context::{Context, Internals};
use crate::str::Uuid;
use crate::time::{Timestamp, ZonedDateTimeArithmetic};

/// A generator of random fake data for a factory's definition, states, and sequences.
///
/// ```no_run
/// # use laravel::model::{Faker, IntoCreate, create, factory, model};
/// # use laravel::time::Timestamp;
/// # #[model] pub struct User { pub id: i64, pub name: String, pub email: String, pub bio: Option<String>, pub joined_at: Timestamp }
/// #[factory(User)]
/// pub struct UserFactory;
///
/// impl UserFactory {
///     fn definition(fake: &mut Faker) -> impl IntoCreate<User> {
///         use laravel::time::ToSpan;
///
///         create!(User {
///             name: fake.name(),
///             email: fake.unique().email(),
///             bio: fake.boolean(50).then(|| fake.paragraph()),
///             joined_at: fake.past(1.year()),
///         })
///     }
/// }
/// ```
///
/// Call [`unique`](Self::unique) for values that don't repeat within the application.
pub struct Faker {
    unique: Arc<UniqueValues>,
}

/// The values that `unique()` has returned in one application, grouped by the method that
/// generated them.
#[derive(Debug, Default)]
pub(crate) struct UniqueValues(Mutex<HashMap<&'static str, HashSet<String>>>);

impl UniqueValues {
    /// Records `value` for `method` and returns whether `method` hadn't returned it before.
    fn claim(&self, method: &'static str, value: &str) -> bool {
        let mut values = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let given = values.entry(method).or_default();
        if given.contains(value) {
            return false;
        }
        given.insert(value.to_owned());
        true
    }
}

impl Faker {
    /// Returns the application's generator.
    #[track_caller]
    pub(crate) fn current() -> Self {
        Self {
            unique: Arc::clone(
                &Context::expect("a model factory")
                    .part::<crate::model::Factories>()
                    .unique,
            ),
        }
    }

    /// Returns a person's full name, such as `Ayla Hirthe`.
    pub fn name(&mut self) -> String {
        Name().fake()
    }

    /// Returns a first name.
    pub fn first_name(&mut self) -> String {
        FirstName().fake()
    }

    /// Returns a last name.
    pub fn last_name(&mut self) -> String {
        LastName().fake()
    }

    /// Returns a user name, such as `ayla_hirthe`.
    pub fn user_name(&mut self) -> String {
        Username().fake()
    }

    /// Returns an email address at `example.com`, `example.org`, or `example.net`. These domains
    /// can't receive mail.
    pub fn email(&mut self) -> String {
        SafeEmail().fake()
    }

    /// Returns a lorem ipsum word.
    pub fn word(&mut self) -> String {
        Word().fake()
    }

    /// Returns a lorem ipsum sentence of 4 to 10 words.
    pub fn sentence(&mut self) -> String {
        Sentence(4..11).fake()
    }

    /// Returns a lorem ipsum paragraph of 3 to 6 sentences.
    pub fn paragraph(&mut self) -> String {
        Paragraph(3..7).fake()
    }

    /// Returns `count` lorem ipsum paragraphs, separated by blank lines.
    pub fn paragraphs(&mut self, count: usize) -> String {
        (0..count).map(|_| self.paragraph()).collect::<Vec<_>>().join("\n\n")
    }

    /// Returns an integer in `range`, such as `fake.number(1..=100)`.
    ///
    /// # Panics
    ///
    /// Panics when the range is empty.
    pub fn number<T: FakeInteger>(&mut self, range: impl RangeBounds<T>) -> T {
        let (low, high) = bounds(&range);
        assert!(low <= high, "`number` needs a range with at least one value");
        T::from_wide(fake::rand::random_range(low..=high))
    }

    /// Returns `true` `percent`% of the time, so `fake.boolean(25)` returns `true` once in four
    /// calls.
    pub fn boolean(&mut self, percent: u8) -> bool {
        fake::rand::random_ratio(u32::from(percent.min(100)), 100)
    }

    /// Returns one of `items`, such as `fake.pick(&["draft", "review", "live"])`.
    ///
    /// # Panics
    ///
    /// Panics when `items` is empty.
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        assert!(!items.is_empty(), "`pick` needs at least one item");
        &items[fake::rand::random_range(0..items.len())]
    }

    /// Returns a time within `span` before [`laravel::now()`](crate::now), such as
    /// `fake.past(30.days())`.
    ///
    /// # Panics
    ///
    /// Panics when `span` reaches beyond the earliest time that a `Timestamp` can hold.
    pub fn past(&mut self, span: impl Into<ZonedDateTimeArithmetic>) -> Timestamp {
        let now = crate::now();
        let start = now
            .checked_sub(span)
            .expect("`past` takes a span within the range of times");
        between(start.timestamp(), now.timestamp())
    }

    /// Returns a time within `span` after [`laravel::now()`](crate::now), such as
    /// `fake.future(1.week())`.
    ///
    /// # Panics
    ///
    /// Panics when `span` reaches beyond the latest time that a `Timestamp` can hold.
    pub fn future(&mut self, span: impl Into<ZonedDateTimeArithmetic>) -> Timestamp {
        let now = crate::now();
        let end = now
            .checked_add(span)
            .expect("`future` takes a span within the range of times");
        between(now.timestamp(), end.timestamp())
    }

    /// Returns a company's name.
    pub fn company(&mut self) -> String {
        CompanyName().fake()
    }

    /// Returns a city's name.
    pub fn city(&mut self) -> String {
        CityName().fake()
    }

    /// Returns a street address, such as `4021 Cassin Lane`.
    pub fn street_address(&mut self) -> String {
        format!(
            "{} {}",
            BuildingNumber().fake::<String>(),
            StreetName().fake::<String>()
        )
    }

    /// Returns a phone number.
    pub fn phone_number(&mut self) -> String {
        PhoneNumber().fake()
    }

    /// Returns a website's URL, such as `https://www.dolor.com`.
    pub fn url(&mut self) -> String {
        format!("https://www.{}.{}", self.word(), DomainSuffix().fake::<String>())
    }

    /// Returns a random version 4 UUID.
    pub fn uuid(&mut self) -> Uuid {
        crate::str::uuid()
    }

    /// Returns a random string of `length` letters and digits.
    pub fn alphanumeric(&mut self, length: usize) -> String {
        crate::str::random(length)
    }

    /// Returns a generator whose values don't repeat within the application, for columns with a
    /// unique index.
    ///
    /// After several repeated draws, the generator adds a number to the value, as in
    /// `ayla.hirthe.2@example.net`, so it never runs out. [`Unique::number`] and
    /// [`Unique::alphanumeric`] can't add a number, so they panic once they've returned nearly
    /// every possible value. The generator only knows the values it returned, not the rows already
    /// in the table.
    pub fn unique(&mut self) -> Unique<'_> {
        Unique(self)
    }
}

impl std::fmt::Debug for Faker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Faker").finish_non_exhaustive()
    }
}

/// Returns a random time from `start` to `end`, in whole seconds.
fn between(start: Timestamp, end: Timestamp) -> Timestamp {
    let second = fake::rand::random_range(start.as_second()..=end.as_second());
    Timestamp::from_second(second).expect("a second between two times is a time")
}

/// The generator that [`Faker::unique`] returns.
///
/// It has the methods of [`Faker`] whose values can fill a column with a unique index. Each
/// method returns a value that it hasn't returned before in the application.
#[derive(Debug)]
pub struct Unique<'a>(&'a mut Faker);

/// The number of repeated values that `unique()` draws again before it adds a number.
const DRAWS: usize = 10;

/// The number of repeated strings that `unique().alphanumeric(..)` draws again before it panics.
const ALPHANUMERIC_DRAWS: usize = 1_000;

impl Unique<'_> {
    /// Returns a person's full name.
    pub fn name(&mut self) -> String {
        self.text("name", Faker::name, |name, number| format!("{name} {number}"))
    }

    /// Returns a first name.
    pub fn first_name(&mut self) -> String {
        self.text("first_name", Faker::first_name, |name, number| {
            format!("{name} {number}")
        })
    }

    /// Returns a last name.
    pub fn last_name(&mut self) -> String {
        self.text("last_name", Faker::last_name, |name, number| format!("{name} {number}"))
    }

    /// Returns a user name.
    pub fn user_name(&mut self) -> String {
        self.text("user_name", Faker::user_name, |name, number| format!("{name}{number}"))
    }

    /// Returns an email address at `example.com`, `example.org`, or `example.net`.
    pub fn email(&mut self) -> String {
        self.text("email", Faker::email, |email, number| match email.split_once('@') {
            Some((local, domain)) => format!("{local}.{number}@{domain}"),
            None => format!("{email}.{number}"),
        })
    }

    /// Returns a lorem ipsum word.
    pub fn word(&mut self) -> String {
        self.text("word", Faker::word, |word, number| format!("{word}{number}"))
    }

    /// Returns a company's name.
    pub fn company(&mut self) -> String {
        self.text("company", Faker::company, |name, number| format!("{name} {number}"))
    }

    /// Returns a phone number.
    pub fn phone_number(&mut self) -> String {
        self.text("phone_number", Faker::phone_number, |phone, number| {
            format!("{phone} x{number}")
        })
    }

    /// Returns a website's URL.
    pub fn url(&mut self) -> String {
        self.text("url", Faker::url, |url, number| format!("{url}/{number}"))
    }

    /// Returns a random string of `length` letters and digits.
    ///
    /// # Panics
    ///
    /// Panics when 1,000 draws in a row repeat strings it already returned, such as after it
    /// returned most of the 62 strings of length 1.
    pub fn alphanumeric(&mut self, length: usize) -> String {
        // A number would change the length, so draw again instead...
        for _ in 0..ALPHANUMERIC_DRAWS {
            let text = self.0.alphanumeric(length);
            if self.0.unique.claim("alphanumeric", &text) {
                return text;
            }
        }
        panic!("`unique().alphanumeric({length})` gave out nearly every string of {length} characters")
    }

    /// Returns an integer in `range`.
    ///
    /// # Panics
    ///
    /// Panics when it has already returned every integer in the range.
    pub fn number<T: FakeInteger>(&mut self, range: impl RangeBounds<T>) -> T {
        let (low, high) = bounds(&range);
        for _ in 0..DRAWS {
            let number = self.0.number(T::from_wide(low)..=T::from_wide(high));
            if self.0.unique.claim("number", &number.to_wide().to_string()) {
                return number;
            }
        }
        (low..=high)
            .find(|number| self.0.unique.claim("number", &number.to_string()))
            .map(T::from_wide)
            .unwrap_or_else(|| panic!("`unique().number(..)` gave out every number from {low} to {high}"))
    }

    /// Returns a value from `make` that `method` hasn't returned before. After [`DRAWS`] repeats,
    /// `vary` adds a number to a value until the value is new.
    fn text(
        &mut self,
        method: &'static str,
        mut make: impl FnMut(&mut Faker) -> String,
        vary: impl Fn(String, usize) -> String,
    ) -> String {
        for _ in 0..DRAWS {
            let value = make(self.0);
            if self.0.unique.claim(method, &value) {
                return value;
            }
        }
        let value = make(self.0);
        (2..)
            .map(|number| vary(value.clone(), number))
            .find(|value| self.0.unique.claim(method, value))
            .expect("numbered values don't run out")
    }
}

/// Returns the low and high ends of `range`, both inclusive.
fn bounds<T: FakeInteger>(range: &impl RangeBounds<T>) -> (i128, i128) {
    let low = match range.start_bound() {
        Bound::Included(low) => low.to_wide(),
        Bound::Excluded(low) => low.to_wide() + 1,
        Bound::Unbounded => T::MIN,
    };
    let high = match range.end_bound() {
        Bound::Included(high) => high.to_wide(),
        Bound::Excluded(high) => high.to_wide() - 1,
        Bound::Unbounded => T::MAX,
    };
    (low, high)
}

/// An integer type that [`Faker::number`] returns.
pub trait FakeInteger: Copy + private::Sealed {
    #[doc(hidden)]
    const MIN: i128;
    #[doc(hidden)]
    const MAX: i128;
    #[doc(hidden)]
    fn to_wide(self) -> i128;
    #[doc(hidden)]
    fn from_wide(value: i128) -> Self;
}

mod private {
    pub trait Sealed {}
}

macro_rules! fake_integers {
    ($($integer:ty),*) => { $(
        impl private::Sealed for $integer {}

        impl FakeInteger for $integer {
            const MIN: i128 = <$integer>::MIN as i128;
            const MAX: i128 = <$integer>::MAX as i128;

            fn to_wide(self) -> i128 {
                i128::from(self)
            }

            fn from_wide(value: i128) -> Self {
                <$integer>::try_from(value).expect("the value is in the range of the type")
            }
        }
    )* };
}

fake_integers!(i8, i16, i32, i64, u8, u16, u32, u64);

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    #[test]
    fn unique_alphanumeric_strings_run_out_with_a_panic() {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut fake = Faker { unique: Arc::default() };
            let mut texts: Vec<String> = (0..20).map(|_| fake.unique().alphanumeric(1)).collect();
            texts.sort_unstable();
            texts.dedup();
            let ran_out = std::panic::catch_unwind(move || {
                for _ in 0..62 {
                    fake.unique().alphanumeric(1);
                }
            });
            sender.send((texts.len(), ran_out.is_err())).unwrap();
        });

        let outcome = receiver.recv_timeout(Duration::from_secs(10));
        assert_eq!(outcome, Ok((20, true)), "62 more strings of 1 character run out");
    }
}
