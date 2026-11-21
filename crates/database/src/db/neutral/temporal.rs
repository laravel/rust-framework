use chrono::{Datelike, Timelike};
use jiff::Timestamp;
use jiff::civil::{Date, DateTime, Time};

pub(super) fn date(value: Date) -> chrono::NaiveDate {
    chrono::NaiveDate::from_ymd_opt(value.year().into(), value.month() as u32, value.day() as u32)
        .expect("Jiff's valid dates fit chrono's wider range")
}

/// `value` truncated to the connection's `precision`, the fractional digits of seconds it keeps.
pub(super) fn time(value: Time, precision: u8) -> chrono::NaiveTime {
    chrono::NaiveTime::from_hms_nano_opt(
        value.hour() as u32,
        value.minute() as u32,
        value.second() as u32,
        truncated(value.subsec_nanosecond() as u32, precision),
    )
    .expect("Jiff's valid times fit chrono")
}

pub(super) fn datetime(value: DateTime, precision: u8) -> chrono::NaiveDateTime {
    date(value.date()).and_time(time(value.time(), precision))
}

pub(super) fn timestamp(value: Timestamp, precision: u8) -> chrono::DateTime<chrono::Utc> {
    // Jiff uses signed subseconds, but chrono requires a nonnegative fraction, including before the epoch...
    let nanos = value.as_nanosecond();
    chrono::DateTime::from_timestamp(
        nanos.div_euclid(1_000_000_000) as i64,
        truncated(nanos.rem_euclid(1_000_000_000) as u32, precision),
    )
    .expect("Jiff's timestamps fit chrono's wider range")
}

/// `value` truncated to `precision`, as a bind of it on a connection with that precision stores it.
/// A model sets the timestamps it writes to this, so it holds what the database stores.
pub(crate) fn truncate_timestamp(value: Timestamp, precision: u8) -> Timestamp {
    let step = i128::from(step(precision));
    let nanos = value.as_nanosecond();

    Timestamp::from_nanosecond(nanos - nanos.rem_euclid(step)).expect("truncating a timestamp stays in range")
}

/// Nanoseconds of a second, truncated to `precision` digits. The databases round a fraction to
/// a column's precision, so a bind with more digits could be stored later than it is.
const fn truncated(nanos: u32, precision: u8) -> u32 {
    nanos - nanos % step(precision)
}

const fn step(precision: u8) -> u32 {
    10_u32.pow(9 - if precision > 9 { 9 } else { precision as u32 })
}

pub(super) fn from_date(value: chrono::NaiveDate) -> Result<Date, sqlx::error::BoxDynError> {
    Ok(Date::new(
        value.year().try_into()?,
        value.month() as i8,
        value.day() as i8,
    )?)
}

pub(super) fn from_time(value: chrono::NaiveTime) -> Result<Time, jiff::Error> {
    Time::new(
        value.hour() as i8,
        value.minute() as i8,
        value.second() as i8,
        value.nanosecond() as i32,
    )
}

pub(super) fn from_datetime(value: chrono::NaiveDateTime) -> Result<DateTime, sqlx::error::BoxDynError> {
    Ok(from_date(value.date())?.to_datetime(from_time(value.time())?))
}

pub(super) fn from_timestamp(value: chrono::DateTime<chrono::Utc>) -> Result<Timestamp, jiff::Error> {
    Timestamp::new(value.timestamp(), value.timestamp_subsec_nanos() as i32)
}

#[cfg(feature = "database-mysql")]
pub(super) fn mysql_time(row: &sqlx::mysql::MySqlRow, index: usize) -> sqlx::Result<chrono::NaiveTime> {
    use sqlx::Row as _;

    let value: sqlx::mysql::types::MySqlTime = row.try_get(index)?;
    if !value.is_valid_time_of_day() {
        return Err(sqlx::Error::ColumnDecode {
            index: index.to_string(),
            source: "database TIME isn't a valid time of day".into(),
        });
    }

    value.try_into().map_err(|error| sqlx::Error::ColumnDecode {
        index: index.to_string(),
        source: error,
    })
}

#[cfg(feature = "database-sqlite")]
pub(super) fn sqlite_timestamp(
    row: &sqlx::sqlite::SqliteRow,
    index: usize,
) -> sqlx::Result<chrono::DateTime<chrono::Utc>> {
    use sqlx::{Row as _, TypeInfo as _, ValueRef as _};

    if row.try_get_raw(index)?.type_info().name() != "REAL" {
        return row.try_get(index);
    }

    let julian: f64 = row.try_get(index)?;
    let timestamp = (julian - 2_440_587.5) * 86_400.0;
    let seconds = timestamp.floor();
    if !timestamp.is_finite() || !(i64::MIN as f64..-(i64::MIN as f64)).contains(&seconds) {
        return Err(sqlx::Error::ColumnDecode {
            index: index.to_string(),
            source: "database Julian day is outside the supported finite range".into(),
        });
    }

    let nanos = ((timestamp - seconds) * 1_000_000_000.0) as u32;
    let seconds = (seconds as i64).checked_add(i64::from(nanos / 1_000_000_000));
    seconds
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, nanos % 1_000_000_000))
        .ok_or_else(|| sqlx::Error::ColumnDecode {
            index: index.to_string(),
            source: "database Julian day is outside the supported finite range".into(),
        })
}

#[cfg(feature = "database-sqlite")]
pub(super) fn sqlite_datetime(row: &sqlx::sqlite::SqliteRow, index: usize) -> sqlx::Result<chrono::NaiveDateTime> {
    use sqlx::{Row as _, TypeInfo as _, ValueRef as _};

    if row.try_get_raw(index)?.type_info().name() == "REAL" {
        return sqlite_timestamp(row, index).map(|value| value.naive_utc());
    }

    row.try_get(index)
}

#[cfg(feature = "database-postgres")]
pub(super) fn guard_postgres(row: &sqlx::postgres::PgRow, index: usize) -> sqlx::Result<()> {
    use sqlx::{Row as _, TypeInfo as _, ValueRef as _};

    let value = row.try_get_raw(index)?;
    if value.format() != sqlx::postgres::PgValueFormat::Binary {
        return Ok(());
    }

    // Native chrono decoding adds without overflow checks and wraps TIME, so reject those values first...
    let epoch = chrono::NaiveDate::from_ymd_opt(2000, 1, 1).expect("valid PostgreSQL epoch");
    let valid = match value.type_info().name() {
        "DATE" => {
            let days =
                <i32 as sqlx::Decode<sqlx::Postgres>>::decode(value).map_err(|error| decode_error(index, error))?;
            epoch
                .checked_add_signed(chrono::TimeDelta::days(i64::from(days)))
                .is_some()
        }
        "TIMESTAMP" | "TIMESTAMPTZ" => {
            let micros =
                <i64 as sqlx::Decode<sqlx::Postgres>>::decode(value).map_err(|error| decode_error(index, error))?;
            epoch
                .and_hms_opt(0, 0, 0)
                .expect("valid midnight")
                .checked_add_signed(chrono::TimeDelta::microseconds(micros))
                .is_some()
        }
        "TIME" => {
            let micros =
                <i64 as sqlx::Decode<sqlx::Postgres>>::decode(value).map_err(|error| decode_error(index, error))?;
            (0..86_400_000_000).contains(&micros)
        }
        _ => true,
    };
    if !valid {
        return Err(decode_error(
            index,
            "database temporal value is outside the supported finite range",
        ));
    }

    Ok(())
}

#[cfg(feature = "database-postgres")]
fn decode_error(index: usize, error: impl Into<sqlx::error::BoxDynError>) -> sqlx::Error {
    sqlx::Error::ColumnDecode {
        index: index.to_string(),
        source: error.into(),
    }
}
