//! Random strings and identifiers.

use std::time::{SystemTime, UNIX_EPOCH};

use ulid::Ulid;
use uuid::Uuid;

const LETTERS: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
const DIGITS: &str = "0123456789";
const SYMBOLS: &str = "~!#$%^&*()-_.,<>?/\\{}[]|:;";

/// A random string of letters and digits.
///
/// ```
/// let token = laravel::str::random(40);
///
/// assert_eq!(token.len(), 40);
/// assert!(token.chars().all(|c| c.is_ascii_alphanumeric()));
/// ```
///
/// # Panics
///
/// Panics when the operating system can't provide random bytes.
#[must_use]
pub fn random(length: usize) -> String {
    try_random(length).expect("The operating system couldn't provide random bytes")
}

/// A random string of letters and digits, or the operating system's error.
pub(crate) fn try_random(length: usize) -> Result<String, getrandom::Error> {
    let alphabet: Vec<char> = format!("{LETTERS}{DIGITS}").chars().collect();

    (0..length).map(|_| Ok(alphabet[below(alphabet.len())?])).collect()
}

/// A random password with letters, digits and symbols, and at least one of
/// each when it's long enough.
///
/// ```
/// let password = laravel::str::password(32);
///
/// assert_eq!(password.chars().count(), 32);
/// assert!(password.chars().any(|c| c.is_ascii_digit()));
/// ```
///
/// # Panics
///
/// Panics when the operating system can't provide random bytes.
#[must_use]
pub fn password(length: usize) -> String {
    let pools: [Vec<char>; 3] = [LETTERS, DIGITS, SYMBOLS].map(|pool| pool.chars().collect());
    let all: Vec<char> = pools.concat();

    let mut password: Vec<char> = shuffled(pools.iter().collect())
        .into_iter()
        .take(length)
        .map(|pool| pick(pool))
        .collect();
    while password.len() < length {
        password.push(pick(&all));
    }

    shuffled(password).into_iter().collect()
}

/// A random version 4 UUID.
///
/// ```
/// let id = laravel::str::uuid();
///
/// assert_eq!(id.get_version_num(), 4);
/// ```
///
/// # Panics
///
/// Panics when the operating system can't provide random bytes.
#[must_use]
pub fn uuid() -> Uuid {
    uuid::Builder::from_random_bytes(bytes()).into_uuid()
}

/// A version 7 UUID: the system time in milliseconds, then random bits, so
/// later IDs sort after earlier ones.
///
/// ```
/// let first = laravel::str::uuid7();
/// std::thread::sleep(std::time::Duration::from_millis(2));
///
/// assert!(laravel::str::uuid7() > first);
/// ```
///
/// # Panics
///
/// Panics when the operating system can't provide random bytes.
#[must_use]
pub fn uuid7() -> Uuid {
    let random: [u8; 10] = bytes();

    uuid::Builder::from_unix_timestamp_millis(milliseconds(), &random).into_uuid()
}

/// A ULID: the system time in milliseconds, then random bits, in 26
/// characters that sort in the order they were created.
///
/// ```
/// let id = laravel::str::ulid();
///
/// assert_eq!(id.to_string().len(), 26);
/// ```
///
/// # Panics
///
/// Panics when the operating system can't provide random bytes.
#[must_use]
pub fn ulid() -> Ulid {
    Ulid::from_parts(milliseconds(), u128::from_be_bytes(bytes()))
}

/// Milliseconds since the Unix epoch, by the system clock.
fn milliseconds() -> u64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();

    u64::try_from(since_epoch.as_millis()).unwrap_or(u64::MAX)
}

fn bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("The operating system couldn't provide random bytes");
    bytes
}

/// A random element.
fn pick<T: Copy>(items: &[T]) -> T {
    items[below(items.len()).expect("The operating system couldn't provide random bytes")]
}

/// The items in a random order.
fn shuffled<T>(mut items: Vec<T>) -> Vec<T> {
    for last in (1..items.len()).rev() {
        let other = below(last + 1).expect("The operating system couldn't provide random bytes");
        items.swap(last, other);
    }

    items
}

/// A random number below `bound`, with every number equally likely.
fn below(bound: usize) -> Result<usize, getrandom::Error> {
    let bound = u64::try_from(bound).expect("a bound fits in 64 bits");
    // Numbers in the last partial run of `bound` would favor the smallest results, so draw again...
    let limit = u64::MAX - u64::MAX % bound;
    loop {
        let number = getrandom::u64()?;
        if number < limit {
            return Ok(usize::try_from(number % bound).expect("the result is below a usize"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_strings_use_every_letter_and_digit() {
        let string = random(4000);

        assert_eq!(string.len(), 4000);
        for c in LETTERS.chars().chain(DIGITS.chars()) {
            assert!(string.contains(c), "{c} is missing");
        }
        assert!(string.chars().all(|c| c.is_ascii_alphanumeric()));
    }

    #[test]
    fn passwords_include_each_kind_of_character() {
        for _ in 0..50 {
            let password = password(3);

            assert_eq!(password.chars().count(), 3);
            assert!(password.chars().any(|c| LETTERS.contains(c)), "{password}");
            assert!(password.chars().any(|c| DIGITS.contains(c)), "{password}");
            assert!(password.chars().any(|c| SYMBOLS.contains(c)), "{password}");
        }
        assert_eq!(password(0), "");
        assert_eq!(password(1).chars().count(), 1);
    }

    #[test]
    fn identifiers_carry_their_version_and_time() {
        let before = milliseconds();
        let (v4, v7, ulid) = (uuid(), uuid7(), ulid());

        assert_eq!(v4.get_version_num(), 4);
        assert_eq!(v7.get_version_num(), 7);
        let (seconds, nanos) = v7.get_timestamp().expect("a v7 UUID has a timestamp").to_unix();
        assert!(seconds * 1000 + u64::from(nanos / 1_000_000) >= before);
        assert!(ulid.timestamp_ms() >= before);
        assert_ne!(uuid(), v4);
    }
}
