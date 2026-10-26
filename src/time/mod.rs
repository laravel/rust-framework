//! Dates and times. This module re-exports [Jiff](https://docs.rs/jiff)'s types,
//! traits and modules, so applications use Laravel Omega's version without adding
//! the dependency. [`Dates`] adds everyday checks, arithmetic and formatting. See
//! [`now`](crate::now).

pub use jiff::{
    Error, RoundMode, SignedDuration, SignedDurationRound, Span, SpanArithmetic, SpanCompare, SpanFieldwise,
    SpanRelativeTo, SpanRound, SpanTotal, Timestamp, TimestampArithmetic, TimestampDifference,
    TimestampDisplayWithOffset, TimestampRound, TimestampSeries, ToSpan, Unit, Zoned, ZonedArithmetic, ZonedDifference,
    ZonedRound, ZonedSeries, ZonedWith, civil, fmt, tz,
};

mod dates;

pub use self::dates::{Dates, today};
