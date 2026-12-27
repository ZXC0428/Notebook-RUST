use crate::database;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use notebook_rust::password::password_matches;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

pub enum Login { Success(Uuid), WrongPassword(Uuid), UnknownAccount }

pub async fn authenticate(username: &str, password: &str) -> Result<Login, String> {
    let mut client = database::connect_test_database().await?;
    let stream = client
        .query(
            "SELECT TOP (1) [ID], [Password] FROM [dbo].[Users] WHERE [UserID] = @P1",
            &[&username],
        )
        .await
        .map_err(|e| format!("Login query failed: {e}"))?;
    let mut rows = stream.into_first_result().await.map_err(|e| format!("Login result failed: {e}"))?;
    let Some(row) = rows.pop() else { return Ok(Login::UnknownAccount) };
    let id = row.try_get::<Uuid, _>(0).map_err(|e| format!("Invalid account ID type: {e}"))?;
    let Some(id) = id else { return Ok(Login::UnknownAccount) };
    let Some(stored) = row.get::<&str, _>(1) else { return Ok(Login::WrongPassword(id)) };
    if !password_matches(stored, password) { return Ok(Login::WrongPassword(id)); }
    // As in Flask; shown on the user management page. Not worth failing a login over.
    if let Err(e) = client.execute("UPDATE dbo.Users SET Last_login=GETDATE() WHERE ID=@P1", &[&id]).await { eprintln!("Last_login update failed: {e}"); }
    Ok(Login::Success(id))
}

/// Set when users reach the site over HTTPS, so the login cookie is never sent over plain HTTP.
pub fn cookie_secure() -> bool { crate::setting_on("NOTEBOOK_RUST_COOKIE_SECURE") }

pub fn make_session_cookie(user_id: Uuid, secret: &str, now: u64) -> Option<String> {
    let expires = now.checked_add(12 * 60 * 60)?;
    let payload = format!("{user_id}.{expires}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(payload.as_bytes());
    let signature = encode_hex(&mac.finalize().into_bytes());
    Some(format!("nb_rust_session={payload}.{signature}; Path=/; HttpOnly; SameSite=Lax; Max-Age=43200{}", if cookie_secure() { "; Secure" } else { "" }))
}

pub fn session_user_id(cookie_header: &str, secret: &str, now: u64) -> Option<Uuid> {
    let value = cookie_header
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix("nb_rust_session="))?;
    let mut fields = value.split('.');
    let user_id = fields.next()?.parse::<Uuid>().ok()?;
    let expires = fields.next()?.parse::<u64>().ok()?;
    let signature = decode_hex(fields.next()?)?;
    if fields.next().is_some() || expires < now { return None; }
    let payload = format!("{user_id}.{expires}");
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(payload.as_bytes());
    mac.verify_slice(&signature).ok()?;
    Some(user_id)
}

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 { return None; }
    value.as_bytes().chunks_exact(2).map(|pair| {
        let hi = (pair[0] as char).to_digit(16)? as u8;
        let lo = (pair[1] as char).to_digit(16)? as u8;
        Some((hi << 4) | lo)
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_session_cannot_be_forged_and_expires() {
        let user_id = Uuid::parse_str("8b6e3c2f-c063-f111-a79b-047f0e4e1d57").unwrap();
        let cookie = make_session_cookie(user_id, "a-long-test-secret", 1_000).unwrap();
        let pair = cookie.split(';').next().unwrap();
        assert_eq!(session_user_id(pair, "a-long-test-secret", 1_001), Some(user_id));
        assert_eq!(session_user_id(pair, "wrong-secret", 1_001), None);
        assert_eq!(session_user_id(pair, "a-long-test-secret", 50_000), None);
        assert_eq!(session_user_id("nb_rust_session=8b6e3c2f-c063-f111-a79b-047f0e4e1d57.999999.sig", "a-long-test-secret", 1_001), None);
    }
}
