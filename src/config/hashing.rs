//! The `hashing` configuration section.

use std::str::FromStr;

use super::{Env, Section};

/// Password hashing, read from the environment by [`Hashing::from_env`].
///
/// ```
/// use laravel::config::{Env, Hashing};
///
/// let hashing = Hashing::from_env(&Env::from_iter([("BCRYPT_ROUNDS", "13")]));
/// assert_eq!(hashing.rounds, 13);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Section)]
pub struct Hashing {
    /// Bcrypt's cost, from `BCRYPT_ROUNDS`. Each extra round doubles the time a hash takes.
    /// The rounds must be between 4 and 31, and a `BCRYPT_ROUNDS` outside that range stops the
    /// application from starting.
    #[env(with = rounds_from_env, default = 12)]
    pub rounds: u32,
}

/// `BCRYPT_ROUNDS`, when it's a cost bcrypt accepts.
fn rounds_from_env(env: &Env) -> Option<u32> {
    env.get::<Rounds>("BCRYPT_ROUNDS").map(|rounds| rounds.0)
}

/// A cost bcrypt accepts, so an invalid one is recorded for startup validation.
struct Rounds(u32);

impl FromStr for Rounds {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let rounds: u32 = value.parse().map_err(|error| format!("{error}"))?;

        if crate::hash::ROUNDS.contains(&rounds) {
            Ok(Self(rounds))
        } else {
            Err("bcrypt's rounds must be between 4 and 31".to_owned())
        }
    }
}
