//! Personal access tokens, which authenticate the session guard's users on requests without a
//! session, such as a mobile app's.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Serialize, Serializer};

use crate::time::Timestamp;

/// The settings of personal access tokens, which [`AuthConfig::tokens`](super::AuthConfig::tokens)
/// turns on.
#[derive(Debug, Clone, Default)]
pub struct TokenConfig {
    prefix: String,
}

impl TokenConfig {
    /// Start every new token with `prefix`, such as `acme_`, so secret scanners, such as GitHub's,
    /// can recognize a leaked token. Tokens made before the change keep working.
    pub fn prefix(&mut self, prefix: impl Into<String>) -> &mut Self {
        self.prefix = prefix.into();
        self
    }
}

/// A token that lets an API client, such as a mobile app, act as a user. It holds neither the
/// token nor its hash, so it serializes safely into a page or a response.
///
/// Get one for its owner with [`find`](Self::find), [`of`](Self::of),
/// [`create`](Self::create), or [`Auth::token`](super::Auth::token). Every token belongs to a
/// user of the session guard's type.
///
/// ```no_run
/// # #[cfg(feature = "database")] mod example {
/// # use laravel::auth::{Authenticatable, PersonalAccessToken};
/// # #[derive(Clone, Authenticatable)] pub struct User { id: i64, password: Option<laravel::hash::PasswordHash>, remember_token: Option<laravel::auth::RememberToken> }
/// use laravel::time::ToSpan;
///
/// async fn issue(user: &User) -> laravel::Result<String> {
///     let token = PersonalAccessToken::create(user, "Deploy script")
///         .abilities(["deployments:create"])
///         .expires_in(30.days())
///         .await?;
///
///     Ok(token.plain_text().to_owned())
/// }
/// # }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct PersonalAccessToken {
    /// The token's ID, which the plain text starts with.
    pub id: i64,
    /// The name it was created with, such as the device it was issued to.
    pub name: String,
    /// What the token may do.
    pub abilities: Abilities,
    /// When the token last authenticated a request, to the minute.
    pub last_used_at: Option<Timestamp>,
    /// When the token stops working. `None` for a token that doesn't expire.
    pub expires_at: Option<Timestamp>,
    /// When the token was created.
    pub created_at: Timestamp,
}

impl PersonalAccessToken {
    /// Whether the token has the ability, such as `orders:create`.
    pub fn can(&self, ability: impl AsRef<str>) -> bool {
        self.abilities.allows(ability.as_ref())
    }
}

/// What a token may do: every ability, or only the abilities listed. Abilities are strings that
/// the application chooses, such as `orders:read`.
///
/// It serializes as the list, with `["*"]` for every ability, and it collects from a list in the
/// same way:
///
/// ```
/// use laravel::auth::Abilities;
///
/// assert_eq!(["*"].into_iter().collect::<Abilities>(), Abilities::All);
/// assert!(["orders:read"].into_iter().collect::<Abilities>().allows("orders:read"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Abilities {
    /// Every ability.
    All,
    /// Only these abilities.
    Only(BTreeSet<String>),
}

impl Abilities {
    /// Whether these abilities include `ability`.
    #[must_use]
    pub fn allows(&self, ability: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(abilities) => abilities.contains(ability),
        }
    }
}

impl<S: Into<String>> FromIterator<S> for Abilities {
    fn from_iter<I: IntoIterator<Item = S>>(abilities: I) -> Self {
        let abilities: BTreeSet<String> = abilities.into_iter().map(Into::into).collect();

        if abilities.contains("*") {
            Self::All
        } else {
            Self::Only(abilities)
        }
    }
}

impl Serialize for Abilities {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::All => ["*"].serialize(serializer),
            Self::Only(abilities) => abilities.serialize(serializer),
        }
    }
}

/// A token just created, with the plain text that the client sends in its `Authorization`
/// header. Show the plain text once: only its hash is stored.
///
/// Its `Debug` leaves the plain text out, and it doesn't implement `Serialize`, so the plain text
/// reaches a response only through [`plain_text`](Self::plain_text).
pub struct NewAccessToken {
    token: PersonalAccessToken,
    plain_text: String,
}

impl NewAccessToken {
    /// The token that the client sends: the [prefix](TokenConfig::prefix), then 59 letters and
    /// digits that hold the token's ID, 40 random characters, and a CRC-32 checksum.
    #[must_use]
    pub fn plain_text(&self) -> &str {
        &self.plain_text
    }

    /// The stored token.
    #[must_use]
    pub const fn token(&self) -> &PersonalAccessToken {
        &self.token
    }

    /// The stored token, without the plain text.
    #[must_use]
    pub fn into_token(self) -> PersonalAccessToken {
        self.token
    }
}

impl fmt::Debug for NewAccessToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewAccessToken")
            .field("token", &self.token)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "database")]
pub use self::store::PendingAccessToken;
#[cfg(feature = "database")]
pub(crate) use self::store::{authenticate, register_commands};

#[cfg(feature = "database")]
mod store {
    use std::fmt;
    use std::future::IntoFuture;

    use futures_util::future::BoxFuture;
    use jiff::{SignedDuration, ZonedArithmetic};
    use sha2::{Digest, Sha256};
    use subtle::ConstantTimeEq;

    use super::{Abilities, NewAccessToken, PersonalAccessToken};
    use crate::auth::{Authenticatable, Provider, Registry};
    use crate::console::{Commands, Console, clap};
    use crate::db::{self, AnyRow, Builder, FromRow, col, values};
    use crate::error::Result;
    use crate::str::try_random;
    use crate::time::Timestamp;

    /// The table that holds personal access tokens.
    const TABLE: &str = "personal_access_tokens";

    /// The columns of a [`PersonalAccessToken`].
    const COLUMNS: [&str; 6] = ["id", "name", "abilities", "last_used_at", "expires_at", "created_at"];

    /// How many base62 digits hold a token's ID: enough for every positive `BIGINT`.
    const ID_LENGTH: usize = 11;

    /// How many random letters and digits a token has, after its ID.
    const ENTROPY: usize = 40;

    /// How many hex digits hold the CRC-32 that ends a token.
    const CHECKSUM: usize = 8;

    const BASE62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

    /// How old `last_used_at` may get before a request updates it, so a busy client doesn't write
    /// on every request.
    const LAST_USED_RESOLUTION: SignedDuration = SignedDuration::from_mins(1);

    fn tokens() -> Builder {
        db::table(TABLE)
    }

    /// The user's ID, as JSON, once the registry confirms that tokens are on for `U`.
    async fn owner<U: Authenticatable>(user: &U) -> Result<serde_json::Value> {
        crate::resolve::<Registry>().await?.tokens::<U>()?;

        Ok(serde_json::to_value(user.auth_id())?)
    }

    impl PersonalAccessToken {
        /// Create a token for `user`, named `name`, such as the device it's for. Await the result
        /// to store the token. It has every ability and never expires, unless
        /// [`abilities`](PendingAccessToken::abilities) and
        /// [`expires_in`](PendingAccessToken::expires_in) say otherwise.
        ///
        /// # Errors
        ///
        /// Fails when the token can't be stored, or with a server error when tokens are off or
        /// `U` isn't the session guard's user type.
        pub fn create<U: Authenticatable>(user: &U, name: impl Into<String>) -> PendingAccessToken<'_, U> {
            PendingAccessToken {
                user,
                name: name.into(),
                abilities: Abilities::All,
                expires_in: None,
            }
        }

        /// The user's tokens, oldest first, including expired ones.
        ///
        /// # Errors
        ///
        /// Fails when the tokens can't be read, or as [`create`](Self::create) does.
        pub async fn of<U: Authenticatable>(user: &U) -> Result<Vec<Self>> {
            let user_id = owner(user).await?;
            let records = tokens()
                .select(COLUMNS)
                .filter(col("user_id").eq(db::user_id_value(&user_id)))
                .order_by("id")
                .get::<Record>()
                .await?;

            Ok(records.into_iter().map(|record| record.0).collect())
        }

        /// The user's token with this ID, or `None` when the user has no such token, such as when
        /// it belongs to another user.
        ///
        /// # Errors
        ///
        /// Fails when the token can't be read, or as [`create`](Self::create) does.
        pub async fn find<U: Authenticatable>(user: &U, id: i64) -> Result<Option<Self>> {
            let user_id = owner(user).await?;
            let record = tokens()
                .select(COLUMNS)
                .filter(col("id").eq(id) & col("user_id").eq(db::user_id_value(&user_id)))
                .first::<Record>()
                .await?;

            Ok(record.map(|record| record.0))
        }

        /// Delete the token, so it stops authenticating requests.
        ///
        /// # Errors
        ///
        /// Fails when the token can't be deleted.
        pub async fn revoke(&self) -> Result<()> {
            tokens().filter(col("id").eq(self.id)).delete().await?;

            Ok(())
        }

        /// Delete every token of the user, and return how many there were.
        ///
        /// # Errors
        ///
        /// Fails when the tokens can't be deleted, or as [`create`](Self::create) does.
        pub async fn revoke_all<U: Authenticatable>(user: &U) -> Result<u64> {
            let user_id = owner(user).await?;

            tokens()
                .filter(col("user_id").eq(db::user_id_value(&user_id)))
                .delete()
                .await
        }
    }

    /// A token to create, from [`PersonalAccessToken::create`]. Await it to store the token.
    #[must_use = "a token is created only when awaited"]
    pub struct PendingAccessToken<'a, U> {
        user: &'a U,
        name: String,
        abilities: Abilities,
        expires_in: Option<ZonedArithmetic>,
    }

    impl<U> fmt::Debug for PendingAccessToken<'_, U> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("PendingAccessToken")
                .field("name", &self.name)
                .field("abilities", &self.abilities)
                .finish_non_exhaustive()
        }
    }

    impl<U> PendingAccessToken<'_, U> {
        /// Give the token only these abilities, such as `["orders:read"]`. `["*"]` gives it every
        /// ability, as leaving this out does.
        pub fn abilities<I>(mut self, abilities: I) -> Self
        where
            I: IntoIterator,
            I::Item: AsRef<str>,
        {
            self.abilities = abilities
                .into_iter()
                .map(|ability| ability.as_ref().to_owned())
                .collect();
            self
        }

        /// Make the token stop working after `span`, such as `30.days()`. Without it, the token
        /// works until it's revoked.
        pub fn expires_in(mut self, span: impl Into<ZonedArithmetic>) -> Self {
            self.expires_in = Some(span.into());
            self
        }
    }

    impl<'a, U: Authenticatable> IntoFuture for PendingAccessToken<'a, U> {
        type Output = Result<NewAccessToken>;
        type IntoFuture = BoxFuture<'a, Result<NewAccessToken>>;

        fn into_future(self) -> Self::IntoFuture {
            Box::pin(self.store())
        }
    }

    impl<U: Authenticatable> PendingAccessToken<'_, U> {
        async fn store(self) -> Result<NewAccessToken> {
            let registry = crate::resolve::<Registry>().await?;
            let config = registry.tokens::<U>()?;
            // Whole seconds, as the table's timestamp columns store them...
            let now = crate::now()
                .with()
                .subsec_nanosecond(0)
                .build()
                .expect("truncating a time to seconds stays in range");
            let expires_at = self
                .expires_in
                .map(|span| now.checked_add(span).map(|at| at.timestamp()))
                .transpose()
                .map_err(|error| crate::error::fail(format!("the token's expiry is out of range: {error}")))?;
            let created_at = now.timestamp();
            let user_id = serde_json::to_value(self.user.auth_id())?;

            let entropy = try_random(ENTROPY)?;
            let id = tokens()
                .insert_get_id(
                    values! {
                        user_id: db::user_id_value(&user_id),
                        name: self.name.as_str(),
                        token: hash(&entropy),
                        abilities: serde_json::to_string(&self.abilities)?,
                        expires_at: expires_at,
                        created_at: created_at,
                    },
                    "id",
                )
                .await?;

            Ok(NewAccessToken {
                plain_text: plain_text(&config.prefix, id, &entropy),
                token: PersonalAccessToken {
                    id,
                    name: self.name,
                    abilities: self.abilities,
                    last_used_at: None,
                    expires_at,
                    created_at,
                },
            })
        }
    }

    /// The token a client sends: the prefix, the ID in base62, the random letters and digits, and
    /// the CRC-32 of the ID and those letters in hex, which lets secret scanners rule out random
    /// strings that start with the prefix.
    fn plain_text(prefix: &str, id: i64, entropy: &str) -> String {
        let mut digits = [b'0'; ID_LENGTH];
        let mut rest = scramble(u64::try_from(id).expect("the database gives tokens positive IDs"));
        for digit in digits.iter_mut().rev() {
            *digit = BASE62[usize::try_from(rest % 62).expect("a base62 digit fits in a usize")];
            rest /= 62;
        }
        let body = format!("{}{entropy}", String::from_utf8_lossy(&digits));

        format!("{prefix}{body}{:08x}", crc32(body.as_bytes()))
    }

    /// The ID and the random letters and digits of a token, read from its end so that tokens keep
    /// working when the prefix changes, or `None` when it isn't a token's shape.
    fn parse(bearer: &str) -> Option<(i64, &str)> {
        let start = bearer.len().checked_sub(ID_LENGTH + ENTROPY + CHECKSUM)?;
        let token = bearer.get(start..)?;
        if !token.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return None;
        }
        let (digits, rest) = token.split_at(ID_LENGTH);
        let scrambled = digits.bytes().try_fold(0_u64, |id, digit| {
            let value = BASE62.iter().position(|candidate| *candidate == digit)?;
            id.checked_mul(62)?.checked_add(u64::try_from(value).ok()?)
        })?;

        Some((i64::try_from(unscramble(scrambled)).ok()?, &rest[..ENTROPY]))
    }

    /// Spread token IDs over every `u64`, so that a token's ID digits look as random as the rest of
    /// it, with MurmurHash3's 64-bit finalizer. It hides the ID only from a glance: anyone may run
    /// [`unscramble`].
    const fn scramble(mut id: u64) -> u64 {
        id ^= id >> 33;
        id = id.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
        id ^= id >> 33;
        id = id.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
        id ^ (id >> 33)
    }

    /// The ID that [`scramble`] turned into `scrambled`. Each step undoes one of its steps, in
    /// reverse: a shift of 33 or more undoes itself, and each multiplier has an inverse modulo 2⁶⁴.
    const fn unscramble(mut scrambled: u64) -> u64 {
        scrambled ^= scrambled >> 33;
        scrambled = scrambled.wrapping_mul(0x9CB4_B2F8_1293_37DB);
        scrambled ^= scrambled >> 33;
        scrambled = scrambled.wrapping_mul(0x4F74_430C_22A5_4005);
        scrambled ^ (scrambled >> 33)
    }

    /// The SHA-256 of a token's random letters and digits, in hex, as the `token` column holds it.
    fn hash(secret: &str) -> String {
        hex::encode(Sha256::digest(secret.as_bytes()))
    }

    /// The CRC-32 (IEEE) of `bytes`.
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0_u32;
        for byte in bytes {
            crc ^= u32::from(*byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }

        !crc
    }

    /// The user and the token that a bearer token authenticates, found by the ID in the token, or
    /// `None` when it doesn't authenticate anyone: a malformed, unknown, or expired token, or one
    /// whose user the provider doesn't find. Fails when the token's `user_id` isn't a `U::Id`.
    pub(crate) async fn authenticate<U: Authenticatable>(
        provider: &dyn Provider<U>,
        bearer: &str,
    ) -> Result<Option<(U, PersonalAccessToken)>> {
        let Some((id, entropy)) = parse(bearer) else {
            return Ok(None);
        };

        let mut columns = vec!["user_id", "token"];
        columns.extend(COLUMNS);
        let Some(Credential {
            user_id,
            hash: stored,
            mut token,
        }) = tokens()
            .select(columns)
            .filter(col("id").eq(id))
            .first::<Credential>()
            .await?
        else {
            return Ok(None);
        };
        let now = crate::model::now();
        if !bool::from(hash(entropy).as_bytes().ct_eq(stored.as_bytes()))
            || token.expires_at.is_some_and(|expires_at| expires_at <= now)
        {
            return Ok(None);
        }

        let user_id = serde_json::from_value::<U::Id>(user_id).map_err(|error| {
            crate::error::fail(format!(
                "the `user_id` of personal access token {} isn't a `{}`: give the column the type of your users' \
                 IDs ({error})",
                token.id,
                std::any::type_name::<U::Id>()
            ))
        })?;
        let Some(user) = provider.find(&user_id).await? else {
            return Ok(None);
        };

        if token.last_used_at.is_none_or(|used| used + LAST_USED_RESOLUTION <= now) {
            match tokens()
                .filter(col("id").eq(token.id))
                .update(values! { last_used_at: now })
                .await
            {
                Ok(_) => token.last_used_at = Some(now),
                Err(error) => crate::report(error),
            }
        }

        Ok(Some((user, token)))
    }

    /// A [`PersonalAccessToken`] read from its row.
    struct Record(PersonalAccessToken);

    impl FromRow for Record {
        fn from_row(row: &AnyRow) -> Result<Self> {
            let abilities: String = row.try_get("abilities")?;

            Ok(Self(PersonalAccessToken {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                abilities: serde_json::from_str::<Vec<String>>(&abilities)?.into_iter().collect(),
                last_used_at: row.try_get("last_used_at")?,
                expires_at: row.try_get("expires_at")?,
                created_at: row.try_get("created_at")?,
            }))
        }
    }

    /// A token's row, with its owner and hash.
    struct Credential {
        user_id: serde_json::Value,
        hash: String,
        token: PersonalAccessToken,
    }

    impl FromRow for Credential {
        fn from_row(row: &AnyRow) -> Result<Self> {
            Ok(Self {
                user_id: user_id(row)?,
                hash: row.try_get("token")?,
                token: Record::from_row(row)?.0,
            })
        }
    }

    /// The `user_id` column, as JSON, whether it holds integers, UUIDs, or other strings.
    fn user_id(row: &AnyRow) -> Result<serde_json::Value> {
        if let Ok(id) = row.try_get::<i64>("user_id") {
            return Ok(id.into());
        }
        if let Ok(id) = row.try_get::<u64>("user_id") {
            return Ok(id.into());
        }
        if let Ok(id) = row.try_get::<uuid::Uuid>("user_id") {
            return Ok(id.to_string().into());
        }

        Ok(row.try_get::<String>("user_id")?.into())
    }

    pub(crate) fn register_commands(commands: &mut Commands) {
        commands.add::<PruneTokens>();
    }

    /// Delete expired personal access tokens.
    #[derive(clap::Parser)]
    #[command(name = "auth:prune-tokens")]
    struct PruneTokens {
        /// Delete tokens that expired more than this many hours ago.
        #[arg(long, default_value_t = 24, value_name = "HOURS")]
        hours: u32,
    }

    #[crate::console::command]
    impl PruneTokens {
        async fn handle(self, console: &mut Console) -> Result<()> {
            let before = crate::now()
                .timestamp()
                .checked_sub(SignedDuration::from_hours(i64::from(self.hours)))
                .unwrap_or(Timestamp::MIN);
            let deleted = tokens().filter(col("expires_at").lt(before)).delete().await?;

            match deleted {
                0 => console.info("No expired personal access tokens found."),
                1 => console.success("1 expired personal access token deleted."),
                deleted => console.success(format!("{deleted} expired personal access tokens deleted.")),
            }
            Ok(())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn checksums_match_crc32b() {
            assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
            assert_eq!(crc32(b""), 0);
        }

        #[test]
        fn tokens_are_the_prefix_the_id_the_random_characters_and_their_checksum() {
            let entropy = "a".repeat(ENTROPY);
            let token = plain_text("acme_", 125, &entropy);
            let body = format!("Bb82ggNLSzL{entropy}");

            assert_eq!(token, format!("acme_{body}{:08x}", crc32(body.as_bytes())));
            assert_eq!(parse(&token), Some((125, entropy.as_str())));
        }

        #[test]
        fn every_positive_id_fits_and_reads_back() {
            let entropy = "Z".repeat(ENTROPY);
            for id in [1, 61, 62, i64::MAX] {
                assert_eq!(parse(&plain_text("", id, &entropy)), Some((id, entropy.as_str())));
            }
            let past_the_largest = format!("zzzzzzzzzzz{entropy}00000000");
            assert_eq!(parse(&past_the_largest), None);
            assert_eq!(parse(&format!("_{}", &past_the_largest[1..])), None);
        }
    }
}
