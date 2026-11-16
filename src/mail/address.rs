use std::fmt;

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::auth::Authenticated;

/// An email address, with an optional display name.
///
/// Strings, `(email, name)` pairs, and your own types convert into addresses, so an application
/// can send to its users directly:
///
/// ```
/// use laravel::mail::Address;
///
/// struct User { email: String, name: String }
///
/// impl From<&User> for Address {
///     fn from(user: &User) -> Self {
///         Address::new(&user.email).with_name(&user.name)
///     }
/// }
///
/// let user = User { email: "taylor@laravel.com".into(), name: "Taylor Otwell".into() };
/// assert_eq!(Address::from(&user).to_string(), "Taylor Otwell <taylor@laravel.com>");
/// ```
///
/// Laravel checks addresses when it renders an email, not when you create them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Address {
    email: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

impl Address {
    /// An address without a display name.
    pub fn new(email: impl Into<String>) -> Self {
        Self {
            email: email.into(),
            name: None,
        }
    }

    /// Show this name alongside the address, as `Taylor Otwell <taylor@laravel.com>`.
    #[must_use]
    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The address itself, such as `taylor@laravel.com`.
    #[must_use]
    pub fn email(&self) -> &str {
        &self.email
    }

    /// The display name, if the address has one.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The address with an international domain in its ASCII form, as `user@xn--bcher-kva.de`,
    /// which providers and MIME headers accept.
    pub(super) fn into_ascii(mut self) -> Self {
        if let Some((local, domain)) = self.email.rsplit_once('@')
            && let Ok(ascii) = idna::domain_to_ascii(domain)
            && ascii != domain
        {
            self.email = format!("{local}@{ascii}");
        }

        self
    }

    pub(super) fn check(&self, role: &str) -> Result<()> {
        if !crate::validation::valid_email(&self.email) {
            return Err(crate::error::fail(format!(
                "the {role} address `{}` isn't a valid email address",
                self.email.escape_debug()
            )));
        }
        if let Some(name) = &self.name {
            super::check_line(name, &format!("the {role} display name"))?;
        }

        Ok(())
    }
}

/// Formats the address as a header value: `Taylor Otwell <taylor@laravel.com>`, with the name
/// quoted when it contains punctuation, or the bare address without a name.
impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(name) = self.name.as_deref().filter(|name| !name.is_empty()) else {
            return f.write_str(&self.email);
        };

        let plain = name
            .chars()
            .all(|c| c.is_alphanumeric() || c == ' ' || "!#$%&'*+-/=?^_`{|}~".contains(c));
        if plain {
            write!(f, "{name} <{}>", self.email)
        } else {
            let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
            write!(f, "\"{escaped}\" <{}>", self.email)
        }
    }
}

impl From<&str> for Address {
    fn from(email: &str) -> Self {
        Self::new(email)
    }
}

impl From<String> for Address {
    fn from(email: String) -> Self {
        Self::new(email)
    }
}

impl From<&String> for Address {
    fn from(email: &String) -> Self {
        Self::new(email)
    }
}

impl From<&Self> for Address {
    fn from(address: &Self) -> Self {
        address.clone()
    }
}

impl<E: Into<String>, N: Into<String>> From<(E, N)> for Address {
    fn from((email, name): (E, N)) -> Self {
        Self::new(email).with_name(name)
    }
}

/// One or more recipients: anything that converts into an [`Address`], an array, `Vec`, or
/// slice of them, or an [`Authenticated`] user whose type converts into an address.
///
/// ```no_run
/// use laravel::mail::{self, Address, Message};
///
/// # struct User { email: String }
/// # impl From<&User> for Address { fn from(user: &User) -> Self { Address::new(&user.email) } }
/// # async fn example(user: User, team: Vec<User>) -> laravel::Result<()> {
/// let message = || Message::new().subject("Hello").text("Hi!");
///
/// mail::to(&user).send(message()).await?;
/// mail::to("taylor@laravel.com").send(message()).await?;
/// mail::to(("taylor@laravel.com", "Taylor Otwell")).send(message()).await?;
/// mail::to(["taylor@laravel.com", "james@laravel.com"]).send(message()).await?;
/// mail::to(&team).send(message()).await?;
/// # Ok(()) }
/// ```
pub trait Recipients {
    /// The recipients' addresses.
    fn into_addresses(self) -> Vec<Address>;
}

impl<T: Into<Address>> Recipients for T {
    fn into_addresses(self) -> Vec<Address> {
        vec![self.into()]
    }
}

impl<T: Into<Address>> Recipients for Vec<T> {
    fn into_addresses(self) -> Vec<Address> {
        self.into_iter().map(Into::into).collect()
    }
}

impl<T: Into<Address>, const N: usize> Recipients for [T; N] {
    fn into_addresses(self) -> Vec<Address> {
        self.into_iter().map(Into::into).collect()
    }
}

/// An authenticated user, through the user type's own conversion, so a handler can write
/// `mail::to(&user)` with an [`Authenticated`] user.
impl<'a, U> Recipients for &'a Authenticated<U>
where
    &'a U: Into<Address>,
{
    fn into_addresses(self) -> Vec<Address> {
        vec![(&self.0).into()]
    }
}

impl<'a, T> Recipients for &'a [T]
where
    &'a T: Into<Address>,
{
    fn into_addresses(self) -> Vec<Address> {
        self.iter().map(Into::into).collect()
    }
}

impl<'a, T> Recipients for &'a Vec<T>
where
    &'a T: Into<Address>,
{
    fn into_addresses(self) -> Vec<Address> {
        self.iter().map(Into::into).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_with_punctuation_are_quoted() {
        assert_eq!(Address::new("a@example.com").to_string(), "a@example.com");
        assert_eq!(
            Address::new("a@example.com").with_name("José Núñez").to_string(),
            "José Núñez <a@example.com>"
        );
        assert_eq!(
            Address::new("a@example.com")
                .with_name("Otwell, Taylor \"T\"")
                .to_string(),
            "\"Otwell, Taylor \\\"T\\\"\" <a@example.com>"
        );
    }

    #[test]
    fn checks_reject_invalid_addresses_and_header_injection() {
        assert!(Address::new("taylor@laravel.com").check("recipient").is_ok());
        assert!(Address::new("not an address").check("recipient").is_err());
        assert!(
            Address::new("a@example.com\r\nBcc: b@example.com")
                .check("recipient")
                .is_err()
        );
        assert!(
            Address::new("a@example.com")
                .with_name("Taylor\r\nBcc: b@example.com")
                .check("recipient")
                .is_err()
        );
    }
}
