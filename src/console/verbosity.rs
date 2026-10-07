/// A command's output detail, selected by the global quiet and verbose flags.
///
/// Levels are ordered, so a higher level includes messages from lower levels.
/// Quiet suppresses ordinary output and progress, while errors remain visible.
///
/// ```no_run
/// # fn example(console: &laravel::console::Console) {
/// use laravel::console::Verbosity;
/// assert_eq!(console.is_verbose(), console.verbosity() >= Verbosity::Verbose);
/// # }
/// ```
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum Verbosity {
    /// Suppress ordinary output (`-q` or `--quiet`).
    Quiet,
    /// Display ordinary output (the default).
    #[default]
    Normal,
    /// Include additional details (`-v`).
    Verbose,
    /// Include highly detailed output (`-vv`).
    VeryVerbose,
    /// Include debugging output (`-vvv`).
    Debug,
}

impl Verbosity {
    pub(super) fn from_matches(matches: &clap::ArgMatches) -> Self {
        if matches.get_flag("quiet") {
            Self::Quiet
        } else {
            match verbose_count(matches) {
                0 => Self::Normal,
                1 => Self::Verbose,
                2 => Self::VeryVerbose,
                _ => Self::Debug,
            }
        }
    }
}

pub(super) fn verbose_count(matches: &clap::ArgMatches) -> u8 {
    let mut count = 0u8;
    let mut current = matches;
    loop {
        count = count.saturating_add(
            current
                .try_get_one::<u8>("verbose")
                .ok()
                .flatten()
                .copied()
                .unwrap_or(0),
        );
        match current.subcommand() {
            Some((_, child)) => current = child,
            None => return count,
        }
    }
}
