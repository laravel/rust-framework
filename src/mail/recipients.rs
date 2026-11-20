use super::Address;
use crate::Result;
use crate::auth::Authenticated;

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

/// Fails unless the address is a valid email address with a display name that fits on one header line.
pub(super) fn check(address: &Address, role: &str) -> Result<()> {
    if !crate::validation::valid_email(address.email()) {
        return Err(crate::error::fail(format!(
            "the {role} address `{}` isn't a valid email address",
            address.email().escape_debug()
        )));
    }
    if let Some(name) = address.name() {
        super::check_line(name, &format!("the {role} display name"))?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_reject_invalid_addresses_and_header_injection() {
        assert!(check(&Address::new("taylor@laravel.com"), "recipient").is_ok());
        assert!(check(&Address::new("not an address"), "recipient").is_err());
        assert!(check(&Address::new("a@example.com\r\nBcc: b@example.com"), "recipient").is_err());
        assert!(
            check(
                &Address::new("a@example.com").with_name("Taylor\r\nBcc: b@example.com"),
                "recipient"
            )
            .is_err()
        );
    }
}
