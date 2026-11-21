use std::fmt;

/// A user's remember token, as a user's `remember_token` column holds. The session guard stores it
/// when a user logs in with "remember me", and the remember cookie holds it.
///
/// Its debug output is `RememberToken([redacted])`, and it implements neither `Serialize` nor
/// `Deserialize`, so a user struct that holds one can't put the token in a page, a JSON response,
/// or a log line by accident. With the `database` feature, it binds and decodes as text.
///
/// ```
/// use laravel::auth::RememberToken;
///
/// let token = RememberToken::from("pT4Rk0bTwqMHBYBDZnq4e1sh");
///
/// assert_eq!(format!("{token:?}"), "RememberToken([redacted])");
/// assert_eq!(token.as_str(), "pT4Rk0bTwqMHBYBDZnq4e1sh");
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct RememberToken(#[doc(hidden)] pub String);

impl RememberToken {
    /// The token, as it's stored.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RememberToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RememberToken([redacted])")
    }
}

impl From<String> for RememberToken {
    fn from(token: String) -> Self {
        Self(token)
    }
}

impl From<&str> for RememberToken {
    fn from(token: &str) -> Self {
        Self(token.to_owned())
    }
}

#[cfg(feature = "database")]
crate::__sqlx_text_newtype!(RememberToken);
