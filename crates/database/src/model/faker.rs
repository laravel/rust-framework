//! Fake data for factories: names, email addresses, text, numbers, and times.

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

/// Fake data for a factory's definition, states, and sequences. Each value is random.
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
/// [`unique`](Self::unique) returns values that don't repeat within the application.
pub struct Faker {
    unique: Arc<UniqueValues>,
}

/// The values that `unique()` gave out in one application, by the method that made them.
#[derive(Debug, Default)]
pub(crate) struct UniqueValues(Mutex<HashMap<&'static str, HashSet<String>>>);

impl UniqueValues {
    /// Record `value` for `method`, and return whether it's new.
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
    /// The application's generator.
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

    /// A person's full name, such as `Ayla Hirthe`.
    pub fn name(&mut self) -> String {
        Name().fake()
    }

    /// A first name.
    pub fn first_name(&mut self) -> String {
        FirstName().fake()
    }

    /// A last name.
    pub fn last_name(&mut self) -> String {
        LastName().fake()
    }

    /// A user name, such as `ayla_hirthe`.
    pub fn user_name(&mut self) -> String {
        Username().fake()
    }

    /// An email address at `example.com`, `example.org`, or `example.net`, domains that can't
    /// receive mail.
    pub fn email(&mut self) -> String {
        SafeEmail().fake()
    }

    /// A lorem ipsum word.
    pub fn word(&mut self) -> String {
        Word().fake()
    }

    /// A lorem ipsum sentence of 4 to 10 words.
    pub fn sentence(&mut self) -> String {
        Sentence(4..11).fake()
    }

    /// A lorem ipsum paragraph of 3 to 6 sentences.
    pub fn paragraph(&mut self) -> String {
        Paragraph(3..7).fake()
    }

    /// `count` lorem ipsum paragraphs, separated by blank lines.
    pub fn paragraphs(&mut self, count: usize) -> String {
        (0..count).map(|_| self.paragraph()).collect::<Vec<_>>().join("\n\n")
    }

    /// An integer in `range`, such as `fake.number(1..=100)`.
    ///
    /// # Panics
    /// Panics when the range is empty.
    pub fn number<T: FakeInteger>(&mut self, range: impl RangeBounds<T>) -> T {
        let (low, high) = bounds(&range);
        assert!(low <= high, "`number` needs a range with at least one value");
        T::from_wide(fake::rand::random_range(low..=high))
    }

    /// `true` `percent`% of the time, so `fake.boolean(25)` is `true` once in four.
    pub fn boolean(&mut self, percent: u8) -> bool {
        fake::rand::random_ratio(u32::from(percent.min(100)), 100)
    }

    /// One of `items`, such as `fake.pick(&["draft", "review", "live"])`.
    ///
    /// # Panics
    /// Panics when `items` is empty.
    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        assert!(!items.is_empty(), "`pick` needs at least one item");
        &items[fake::rand::random_range(0..items.len())]
    }

    /// A time within `span` before [`laravel::now()`](crate::now), such as `fake.past(30.days())`.
    ///
    /// # Panics
    /// Panics when the span reaches past the range of times.
    pub fn past(&mut self, span: impl Into<ZonedDateTimeArithmetic>) -> Timestamp {
        let now = crate::now();
        let start = now
            .checked_sub(span)
            .expect("`past` takes a span within the range of times");
        between(start.timestamp(), now.timestamp())
    }

    /// A time within `span` after [`laravel::now()`](crate::now), such as `fake.future(1.week())`.
    ///
    /// # Panics
    /// Panics when the span reaches past the range of times.
    pub fn future(&mut self, span: impl Into<ZonedDateTimeArithmetic>) -> Timestamp {
        let now = crate::now();
        let end = now
            .checked_add(span)
            .expect("`future` takes a span within the range of times");
        between(now.timestamp(), end.timestamp())
    }

    /// A company's name.
    pub fn company(&mut self) -> String {
        CompanyName().fake()
    }

    /// A city's name.
    pub fn city(&mut self) -> String {
        CityName().fake()
    }

    /// A street address, such as `4021 Cassin Lane`.
    pub fn street_address(&mut self) -> String {
        format!(
            "{} {}",
            BuildingNumber().fake::<String>(),
            StreetName().fake::<String>()
        )
    }

    /// A phone number.
    pub fn phone_number(&mut self) -> String {
        PhoneNumber().fake()
    }

    /// A website's URL, such as `https://www.dolor.com`.
    pub fn url(&mut self) -> String {
        format!("https://www.{}.{}", self.word(), DomainSuffix().fake::<String>())
    }

    /// A random version 4 UUID.
    pub fn uuid(&mut self) -> Uuid {
        crate::str::uuid()
    }

    /// A random string of `length` letters and digits.
    pub fn alphanumeric(&mut self, length: usize) -> String {
        crate::str::random(length)
    }

    /// A generator whose values don't repeat within the application, for columns with a unique
    /// index. After a few values that repeat, it adds a number, as in `ayla.hirthe.2@example.net`,
    /// so it doesn't run out. [`Unique::number`] and [`Unique::alphanumeric`] can't add a number,
    /// so they panic once they've given out nearly every value. It knows only the values it gave
    /// out, not the rows in the table.
    pub fn unique(&mut self) -> Unique<'_> {
        Unique(self)
    }
}

impl std::fmt::Debug for Faker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Faker").finish_non_exhaustive()
    }
}

/// A random time from `start` to `end`, in whole seconds.
fn between(start: Timestamp, end: Timestamp) -> Timestamp {
    let second = fake::rand::random_range(start.as_second()..=end.as_second());
    Timestamp::from_second(second).expect("a second between two times is a time")
}

/// The values of [`Faker::unique`]: the methods of [`Faker`] whose values a unique index can
/// hold, each returning a value that it hasn't returned before in the application.
#[derive(Debug)]
pub struct Unique<'a>(&'a mut Faker);

/// How many repeated values `unique()` draws again before it adds a number.
const DRAWS: usize = 10;

/// How many repeated strings `unique().alphanumeric(..)` draws again before it gives up.
const ALPHANUMERIC_DRAWS: usize = 1_000;

impl Unique<'_> {
    /// A person's full name.
    pub fn name(&mut self) -> String {
        self.text("name", Faker::name, |name, number| format!("{name} {number}"))
    }

    /// A first name.
    pub fn first_name(&mut self) -> String {
        self.text("first_name", Faker::first_name, |name, number| {
            format!("{name} {number}")
        })
    }

    /// A last name.
    pub fn last_name(&mut self) -> String {
        self.text("last_name", Faker::last_name, |name, number| format!("{name} {number}"))
    }

    /// A user name.
    pub fn user_name(&mut self) -> String {
        self.text("user_name", Faker::user_name, |name, number| format!("{name}{number}"))
    }

    /// An email address at `example.com`, `example.org`, or `example.net`.
    pub fn email(&mut self) -> String {
        self.text("email", Faker::email, |email, number| match email.split_once('@') {
            Some((local, domain)) => format!("{local}.{number}@{domain}"),
            None => format!("{email}.{number}"),
        })
    }

    /// A lorem ipsum word.
    pub fn word(&mut self) -> String {
        self.text("word", Faker::word, |word, number| format!("{word}{number}"))
    }

    /// A company's name.
    pub fn company(&mut self) -> String {
        self.text("company", Faker::company, |name, number| format!("{name} {number}"))
    }

    /// A phone number.
    pub fn phone_number(&mut self) -> String {
        self.text("phone_number", Faker::phone_number, |phone, number| {
            format!("{phone} x{number}")
        })
    }

    /// A website's URL.
    pub fn url(&mut self) -> String {
        self.text("url", Faker::url, |url, number| format!("{url}/{number}"))
    }

    /// A random string of `length` letters and digits.
    ///
    /// # Panics
    /// Panics when 1,000 draws in a row repeat strings that it gave out, such as once it gave out
    /// most of the 62 strings of length 1.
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

    /// An integer in `range`.
    ///
    /// # Panics
    /// Panics when every integer in the range has been given out.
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

    /// A value of `make` that `method` hasn't given out. After [`DRAWS`] repeats, `vary` adds a
    /// number to a value until it's new.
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

/// The low and high end of `range`, inclusive.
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
