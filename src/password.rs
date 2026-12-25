use pbkdf2::pbkdf2_hmac;
use scrypt::{scrypt, Params as ScryptParams};
use sha2::Sha256;
use subtle::ConstantTimeEq;

/// Verifies the plain-text, PBKDF2, and scrypt values accepted by the Flask app.
/// The plain-text branch is kept only for existing legacy rows; callers should
/// replace those rows with a hash after a successful login.
pub fn password_matches(stored: &str, provided: &str) -> bool {
    if !stored.contains('$') {
        return stored.as_bytes().ct_eq(provided.as_bytes()).into();
    }

    let mut fields = stored.split('$');
    let Some(spec) = fields.next() else { return false };
    let Some(salt) = fields.next() else { return false };
    let Some(encoded_hash) = fields.next() else { return false };
    if fields.next().is_some() || salt.is_empty() {
        return false;
    }
    let Some(expected) = decode_hex(encoded_hash) else { return false };
    if expected.is_empty() {
        return false;
    }

    let mut actual = vec![0u8; expected.len()];
    let parts: Vec<_> = spec.split(':').collect();
    match parts.as_slice() {
        ["pbkdf2", "sha256", iterations] => {
            let Ok(iterations) = iterations.parse::<u32>() else { return false };
            if iterations == 0 { return false; }
            pbkdf2_hmac::<Sha256>(provided.as_bytes(), salt.as_bytes(), iterations, &mut actual);
        }
        ["scrypt", n, r, p] => {
            let (Ok(n), Ok(r), Ok(p)) = (n.parse::<u32>(), r.parse::<u32>(), p.parse::<u32>()) else { return false };
            if n < 2 || !n.is_power_of_two() { return false; }
            let Ok(params) = ScryptParams::new(n.trailing_zeros() as u8, r, p, actual.len()) else { return false };
            if scrypt(provided.as_bytes(), salt.as_bytes(), &params, &mut actual).is_err() { return false; }
        }
        _ => return false,
    }
    bool::from(actual.as_slice().ct_eq(expected.as_slice()))
}

/// Creates the same scrypt format Werkzeug's `generate_password_hash` produces,
/// so accounts made here also work in the Flask app.
pub fn generate_password_hash(password: &str) -> String {
    let salt = uuid::Uuid::new_v4().simple().to_string();
    let params = ScryptParams::new(15, 8, 1, 64).expect("fixed scrypt parameters are valid");
    let mut hash = [0u8; 64];
    scrypt(password.as_bytes(), salt.as_bytes(), &params, &mut hash).expect("64-byte output is valid");
    let hex: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("scrypt:32768:8:1${salt}${hex}")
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

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn generated_hash_verifies_and_is_salted() {
        let stored = generate_password_hash("測試abc123");
        assert!(password_matches(&stored, "測試abc123"));
        assert!(!password_matches(&stored, "abc123"));
        assert_ne!(stored, generate_password_hash("測試abc123"));
    }

    #[test]
    fn verifies_plain_text_and_rejects_mismatches() {
        assert!(password_matches("legacy", "legacy"));
        assert!(!password_matches("legacy", "other"));
    }

    #[test]
    fn verifies_werkzeug_pbkdf2_sha256_format() {
        let mut hash = [0u8; 32];
        pbkdf2_hmac::<Sha256>(b"secret", b"salt-value", 1000, &mut hash);
        let stored = format!("pbkdf2:sha256:1000$salt-value${}", hex(&hash));
        assert!(password_matches(&stored, "secret"));
        assert!(!password_matches(&stored, "wrong"));
    }

    #[test]
    fn verifies_werkzeug_scrypt_format() {
        let params = ScryptParams::new(10, 8, 1, 32).unwrap();
        let mut hash = [0u8; 32];
        scrypt(b"secret", b"salt-value", &params, &mut hash).unwrap();
        let stored = format!("scrypt:1024:8:1$salt-value${}", hex(&hash));
        assert!(password_matches(&stored, "secret"));
        assert!(!password_matches(&stored, "wrong"));
    }
}
