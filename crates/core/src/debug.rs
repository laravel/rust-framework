//! Dump values while debugging, as PHP Laravel's `dump` and `dd` do.

use std::fmt;
use std::panic::Location;

/// Prints a value with [`Debug`](fmt::Debug) formatting and returns it.
///
/// Use this while developing to inspect a value without stopping the request or
/// command. Prefer the [`dump!`](crate::dump!) macro when you want the source
/// location and expression name in the output, when dumping several values, or
/// when dumping a map-like list of labeled values.
///
/// Any [`Debug`] value works: structs, enums, arrays, slices, [`Vec`], maps, and
/// calculation results.
///
/// ```
/// let users = vec!["Taylor", "Mohamed"];
/// let users = laravel::dump(users);
/// assert_eq!(users, ["Taylor", "Mohamed"]);
/// ```
#[track_caller]
pub fn dump<T: fmt::Debug>(value: T) -> T {
    write_dump(Location::caller(), None, &value);
    value
}

/// Prints a value with [`Debug`](fmt::Debug) formatting, then panics.
///
/// Like PHP Laravel's `dd`, this stops execution after printing. In an HTTP
/// handler the framework catches the panic, reports it, and renders a `500`
/// (the debug page when `APP_DEBUG` is on), including the dumped value in the
/// panic message. Prefer the [`dd!`](crate::dd!) macro when you want the source
/// location and expression name in the output, when dumping several values, or
/// when dumping a map-like list of labeled values (arrays, maps, calculations).
///
/// ```should_panic
/// laravel::dd("still looking at this");
/// ```
///
/// # Panics
///
/// Always panics after printing the value.
#[track_caller]
pub fn dd(value: impl fmt::Debug) -> ! {
    die(Location::caller(), None, &value)
}

fn write_dump(location: &Location<'_>, label: Option<&str>, value: &impl fmt::Debug) {
    eprintln!("{}", format_dump(location, label, value));
}

fn format_dump(location: &Location<'_>, label: Option<&str>, value: &impl fmt::Debug) -> String {
    match label {
        Some(label) => format!("[{}:{}] {label} = {value:#?}", location.file(), location.line()),
        None => format!("[{}:{}] {value:#?}", location.file(), location.line()),
    }
}

fn format_entries(location: &Location<'_>, entries: &[(&str, String)]) -> String {
    let mut body = String::from("[\n");
    for (key, value) in entries {
        for (index, line) in value.lines().enumerate() {
            if index == 0 {
                body.push_str(&format!("    {key} => {line}\n"));
            } else {
                body.push_str(&format!("    {line}\n"));
            }
        }
    }
    body.push(']');
    format!("[{}:{}] {body}", location.file(), location.line())
}

#[track_caller]
fn die(location: &Location<'_>, label: Option<&str>, value: &impl fmt::Debug) -> ! {
    let dump = format_dump(location, label, value);
    eprintln!("{dump}");
    panic!("dd():\n{dump}")
}

#[track_caller]
fn die_entries(location: &Location<'_>, entries: &[(&str, String)]) -> ! {
    let dump = format_entries(location, entries);
    eprintln!("{dump}");
    panic!("dd():\n{dump}")
}

/// Prints one or more values with [`Debug`](fmt::Debug) formatting and returns
/// the last value (or `()` when called with no arguments or with a map of
/// labeled entries).
///
/// Each value is labeled with its source expression and the file and line of the
/// `dump!` call, similar to [`dbg!`]. Pass a map of keys to values — like PHP
/// Laravel's associative array — to dump labeled calculations, maps, or arrays
/// in one shot:
///
/// ```
/// let name = "Taylor";
/// laravel::dump!(name);
/// let pair = laravel::dump!(1 + 1, "two");
/// assert_eq!(pair, "two");
///
/// let salary = 5_000;
/// let bonus = 500;
/// laravel::dump!([
///     "salary" => salary,
///     "bonus" => bonus,
///     "gross" => salary + bonus,
/// ]);
/// ```
#[macro_export]
macro_rules! dump {
    () => {{
        $crate::debug::write_dump_at(::std::panic::Location::caller(), ::std::option::Option::None, &());
    }};
    ([ $($key:tt => $value:expr),+ $(,)? ]) => {{
        $crate::dump!($($key => $value),+)
    }};
    ($($key:tt => $value:expr),+ $(,)?) => {{
        let location = ::std::panic::Location::caller();
        let entries = [
            $((
                $crate::__debug_entry_key!($key),
                ::std::format!("{:#?}", $value),
            ),)+
        ];
        $crate::debug::write_entries_at(location, &entries);
    }};
    ($value:expr $(,)?) => {{
        match $value {
            value => {
                $crate::debug::write_dump_at(
                    ::std::panic::Location::caller(),
                    ::std::option::Option::Some(::std::stringify!($value)),
                    &value,
                );
                value
            }
        }
    }};
    ($first:expr, $($rest:expr),+ $(,)?) => {{
        $crate::dump!($first);
        $crate::dump!($($rest),+)
    }};
}

/// Prints one or more values with [`Debug`](fmt::Debug) formatting, then panics.
///
/// Like PHP Laravel's `dd`, this stops execution after printing. In an HTTP
/// handler the framework catches the panic, reports it, and renders a `500`
/// (the debug page when `APP_DEBUG` is on), including the dumped values in the
/// panic message.
///
/// Pass any [`Debug`] value — structs, arrays, [`Vec`]s, maps — or a map of
/// labeled entries like PHP's associative array:
///
/// ```should_panic
/// let result = 42;
/// let salary = 5_000;
/// let bonus = 500;
/// let gross_salary = salary + bonus;
/// let total_expenses = 1_200;
/// let net_salary = gross_salary - total_expenses;
/// let status = "ok";
///
/// laravel::dd!([
///     "result" => result,
///     "salary" => salary,
///     "bonus" => bonus,
///     "gross_salary" => gross_salary,
///     "total_expenses" => total_expenses,
///     "net_salary" => net_salary,
///     "status" => status,
/// ]);
/// ```
///
/// # Panics
///
/// Always panics after printing the values.
#[macro_export]
macro_rules! dd {
    () => {{
        $crate::debug::die_at(::std::panic::Location::caller(), ::std::option::Option::None, &())
    }};
    ([ $($key:tt => $value:expr),+ $(,)? ]) => {{
        $crate::dd!($($key => $value),+)
    }};
    ($($key:tt => $value:expr),+ $(,)?) => {{
        let location = ::std::panic::Location::caller();
        let entries = [
            $((
                $crate::__debug_entry_key!($key),
                ::std::format!("{:#?}", $value),
            ),)+
        ];
        $crate::debug::die_entries_at(location, &entries)
    }};
    ($value:expr $(,)?) => {{
        match $value {
            value => $crate::debug::die_at(
                ::std::panic::Location::caller(),
                ::std::option::Option::Some(::std::stringify!($value)),
                &value,
            ),
        }
    }};
    ($first:expr, $($rest:expr),+ $(,)?) => {{
        $crate::dump!($first);
        $crate::dd!($($rest),+)
    }};
}

/// Turns a map key token into a `&'static str` label for dump output.
#[doc(hidden)]
#[macro_export]
macro_rules! __debug_entry_key {
    ($key:literal) => {{
        // Keys must be string literals (or idents); this rejects numeric keys at compile time.
        const KEY: &str = $key;
        KEY
    }};
    ($key:ident) => {
        ::std::stringify!($key)
    };
}

/// Writes a dump line. Used by [`dump!`]; prefer that macro or [`dump`] from
/// application code.
#[doc(hidden)]
pub fn write_dump_at(location: &Location<'_>, label: Option<&str>, value: &impl fmt::Debug) {
    write_dump(location, label, value);
}

/// Writes labeled dump entries. Used by [`dump!`].
#[doc(hidden)]
pub fn write_entries_at(location: &Location<'_>, entries: &[(&str, String)]) {
    eprintln!("{}", format_entries(location, entries));
}

/// Dumps a value and panics. Used by [`dd!`]; prefer that macro or [`dd`] from
/// application code.
#[doc(hidden)]
#[track_caller]
pub fn die_at(location: &Location<'_>, label: Option<&str>, value: &impl fmt::Debug) -> ! {
    die(location, label, value)
}

/// Dumps labeled entries and panics. Used by [`dd!`].
#[doc(hidden)]
#[track_caller]
pub fn die_entries_at(location: &Location<'_>, entries: &[(&str, String)]) -> ! {
    die_entries(location, entries)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn dump_returns_the_value() {
        assert_eq!(dump(41) + 1, 42);
        assert_eq!(crate::dump!(2 * 21), 42);
    }

    #[test]
    fn dump_macro_returns_the_last_value() {
        assert_eq!(crate::dump!("first", "second"), "second");
    }

    #[test]
    fn dump_map_entries_and_collections() {
        let salary = 5_000;
        let bonus = 250;
        crate::dump!([
            "salary" => salary,
            "bonus" => bonus,
            "gross" => salary + bonus,
        ]);

        let mut totals = BTreeMap::new();
        totals.insert("net", 4_050);
        let totals = dump(totals);
        assert_eq!(totals["net"], 4_050);

        assert_eq!(dump([1, 2, 3]), [1, 2, 3]);
    }

    #[test]
    #[should_panic(expected = "dd():")]
    fn dd_panics_after_printing() {
        dd("inspect me");
    }

    #[test]
    #[should_panic(expected = "dd():")]
    fn dd_macro_panics_after_printing() {
        let name = "Taylor";
        crate::dd!(name, name.len());
    }

    #[test]
    #[should_panic(expected = "inspect me")]
    fn dd_includes_the_value_in_the_panic() {
        dd("inspect me");
    }

    #[test]
    #[should_panic(expected = "gross_salary")]
    fn dd_map_entries_like_php_associative_array() {
        let result = 42;
        let salary = 5_000;
        let bonus = 500;
        let gross_salary = salary + bonus;
        let total_expenses = 1_200;
        let net_salary = gross_salary - total_expenses;
        let status = "ok";

        crate::dd!([
            "result" => result,
            "salary" => salary,
            "bonus" => bonus,
            "gross_salary" => gross_salary,
            "total_expenses" => total_expenses,
            "net_salary" => net_salary,
            "status" => status,
        ]);
    }

    #[test]
    #[should_panic(expected = "salary =>")]
    fn dd_supports_ident_keys() {
        let salary = 5_000;
        crate::dd!(salary => salary, bonus => 500);
    }

    #[test]
    #[should_panic(expected = "net")]
    fn dd_supports_maps_and_arrays() {
        let mut values = BTreeMap::new();
        values.insert("net", 4_050);
        dd(values);
    }
}
