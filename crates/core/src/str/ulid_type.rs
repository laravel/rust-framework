use std::fmt;
use std::ops::Deref;
use std::str::FromStr;

use ::ulid::DecodeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A ULID, a 26-character ID that holds the system time in milliseconds followed by random bits.
///
/// It displays, serializes, and is stored in lowercase, as Laravel's `HasUlids` does. Parsing
/// accepts either case, so rows that were written in uppercase still load.
///
/// ```
/// use laravel::str::Ulid;
///
/// let id = Ulid::new();
/// assert_eq!(id.to_string(), id.to_string().to_lowercase());
///
/// let id: Ulid = "01ARZ3NDEKTSV4RRFFQ69G5FAV".parse().unwrap();
/// assert_eq!(id.to_string(), "01arz3ndektsv4rrffq69g5fav");
/// ```
///
/// A model whose key is a `Ulid` generates it on create. The type dereferences to the `ulid`
/// crate's `Ulid`, so `timestamp_ms` and its other methods are available.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Ulid(::ulid::Ulid);

impl Ulid {
    /// Generates a ULID stamped with the system time. See [`ulid`](super::ulid).
    #[must_use]
    pub fn new() -> Self {
        super::ulid()
    }

    /// Builds a ULID from a time in milliseconds since the Unix epoch and 80 random bits.
    #[must_use]
    pub const fn from_parts(timestamp_ms: u64, random: u128) -> Self {
        Self(::ulid::Ulid::from_parts(timestamp_ms, random))
    }

    /// Returns the `ulid` crate's value, whose own formatting is uppercase.
    #[must_use]
    pub const fn into_inner(self) -> ::ulid::Ulid {
        self.0
    }
}

impl Deref for Ulid {
    type Target = ::ulid::Ulid;

    fn deref(&self) -> &::ulid::Ulid {
        &self.0
    }
}

impl fmt::Display for Ulid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut buffer = [0; ::ulid::ULID_LEN];
        let text = self.0.array_to_str(&mut buffer);

        formatter.pad(&text.to_ascii_lowercase())
    }
}

impl FromStr for Ulid {
    type Err = DecodeError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        ::ulid::Ulid::from_string(text).map(Self)
    }
}

impl From<::ulid::Ulid> for Ulid {
    fn from(ulid: ::ulid::Ulid) -> Self {
        Self(ulid)
    }
}

impl From<Ulid> for ::ulid::Ulid {
    fn from(ulid: Ulid) -> Self {
        ulid.0
    }
}

impl Serialize for Ulid {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Ulid {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        ::ulid::Ulid::deserialize(deserializer).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_serializes_in_lowercase_and_parses_either_case() {
        let id: Ulid = "01ARZ3NDEKTSV4RRFFQ69G5FAV".parse().unwrap();

        assert_eq!(id.to_string(), "01arz3ndektsv4rrffq69g5fav");
        assert_eq!(serde_json::to_string(&id).unwrap(), "\"01arz3ndektsv4rrffq69g5fav\"");
        assert_eq!(
            serde_json::from_str::<Ulid>("\"01arz3ndektsv4rrffq69g5fav\"").unwrap(),
            id
        );
        assert_eq!(
            serde_json::from_str::<Ulid>("\"01ARZ3NDEKTSV4RRFFQ69G5FAV\"").unwrap(),
            id
        );
        assert!("not-a-ulid".parse::<Ulid>().is_err());
        assert_eq!(id.timestamp_ms(), ::ulid::Ulid::from(id).timestamp_ms());
    }
}
