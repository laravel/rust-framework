//! Dump values while debugging, as PHP Laravel's `dump` and `dd` do.

use std::fmt;
use std::panic::Location;

/// Prints a value with [`Debug`](fmt::Debug) formatting and returns it.
///
/// Use this while developing to inspect a value without stopping the request or
/// command. Prefer the [`dump!`](crate::dump!) macro when you want the source
/// location and expression name in the output, or when dumping several values.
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
/// location and expression name in the output, or when dumping several values.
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

#[track_caller]
fn die(location: &Location<'_>, label: Option<&str>, value: &impl fmt::Debug) -> ! {
    let dump = format_dump(location, label, value);
    eprintln!("{dump}");
    panic!("dd():\n{dump}")
}

/// Prints one or more values with [`Debug`](fmt::Debug) formatting and returns
/// the last value (or `()` when called with no arguments).
///
/// Each value is labeled with its source expression and the file and line of the
/// `dump!` call, similar to [`dbg!`]:
///
/// ```
/// let name = "Taylor";
/// laravel::dump!(name);
/// let pair = laravel::dump!(1 + 1, "two");
/// assert_eq!(pair, "two");
/// ```
#[macro_export]
macro_rules! dump {
    () => {{
        $crate::debug::write_dump_at(::std::panic::Location::caller(), ::std::option::Option::None, &());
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
/// ```should_panic
/// let user = ("Taylor", 1);
/// laravel::dd!(user);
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

/// Writes a dump line. Used by [`dump!`]; prefer that macro or [`dump`] from
/// application code.
#[doc(hidden)]
pub fn write_dump_at(location: &Location<'_>, label: Option<&str>, value: &impl fmt::Debug) {
    write_dump(location, label, value);
}

/// Dumps a value and panics. Used by [`dd!`]; prefer that macro or [`dd`] from
/// application code.
#[doc(hidden)]
#[track_caller]
pub fn die_at(location: &Location<'_>, label: Option<&str>, value: &impl fmt::Debug) -> ! {
    die(location, label, value)
}

#[cfg(test)]
mod tests {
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
}
