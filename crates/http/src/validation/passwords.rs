use serde_json::Value;

use super::Field;
use super::messages::Message;
use crate::hash::Password;

/// Whether the field holds the logged-in user's password. Guests and users without a password fail.
pub(super) async fn current_password(field: &Field<'_>) -> crate::Result<Option<Message>> {
    let request = field.request("current_password")?;
    let failed = Some(Message::rule("current_password"));
    let Some(password) = field.value.and_then(Value::as_str) else {
        return Ok(failed);
    };

    let matches = crate::http::identity::check_password(request, &Password::from(password)).await?;

    Ok(if matches { None } else { failed })
}
