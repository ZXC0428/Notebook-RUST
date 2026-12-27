//! Gmail SMTP sender using the same settings as Notebook-Flask's `modules/gmail_mailer.py`.

use lettre::{message::{header::ContentType, Mailbox}, transport::smtp::authentication::Credentials, Message, SmtpTransport, Transport};
use std::{env, time::Duration};

pub const NOT_CONFIGURED: &str = "電子郵件寄送尚未設定。";
pub const UNAVAILABLE: &str = "電子郵件服務暫時無法使用。";

pub struct Settings {
    enabled: bool,
    sender: String,
    app_password: String,
    pub suggest_binding: bool,
    pub code_minutes: i32,
    pub resend_seconds: i32,
    pub max_per_hour: i32,
}

fn flag(name: &str, default: bool) -> bool {
    env::var(name).map_or(default, |v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
}
fn number(name: &str, default: i32) -> i32 {
    env::var(name).ok().and_then(|v| v.trim().parse().ok()).filter(|n| *n > 0).unwrap_or(default)
}

impl Settings {
    pub fn from_env() -> Self {
        let enabled = flag("GMAIL_SMTP_ENABLED", false);
        Self {
            enabled,
            sender: env::var("GMAIL_SENDER_EMAIL").unwrap_or_default().trim().to_owned(),
            app_password: env::var("GMAIL_SMTP_APP_PASSWORD").unwrap_or_default().replace(' ', ""),
            suggest_binding: flag("EMAIL_VERIFICATION_ENABLED", enabled),
            code_minutes: number("PASSWORD_CODE_MINUTES", 10),
            resend_seconds: number("VERIFICATION_CODE_RESEND_SECONDS", 60),
            max_per_hour: number("VERIFICATION_CODE_MAX_PER_HOUR", 5),
        }
    }

    pub fn can_send(&self) -> bool {
        self.enabled && !self.sender.is_empty() && !self.app_password.is_empty()
    }
}

fn build(sender: &str, recipient: &str, subject: &str, body: String) -> Result<Message, String> {
    let mailbox = |address: &str| address.parse::<Mailbox>().map_err(|e| e.to_string());
    Message::builder()
        .from(mailbox(sender)?)
        .to(mailbox(recipient)?)
        .subject(subject)
        .header(ContentType::TEXT_PLAIN)
        .body(body)
        .map_err(|e| e.to_string())
}

/// Errors are safe to show; the cause is only printed on the console.
pub async fn send(settings: &Settings, recipient: &str, subject: &str, body: String) -> Result<(), &'static str> {
    if !settings.can_send() { return Err(NOT_CONFIGURED); }
    let result = async {
        let message = build(&settings.sender, recipient, subject, body)?;
        let transport = SmtpTransport::relay("smtp.gmail.com").map_err(|e| e.to_string())?
            .credentials(Credentials::new(settings.sender.clone(), settings.app_password.clone()))
            .timeout(Some(Duration::from_secs(15)))
            .build();
        tokio::task::spawn_blocking(move || transport.send(&message).map(|_| ()).map_err(|e| e.to_string()))
            .await.map_err(|e| e.to_string())?
    }.await;
    result.map_err(|error: String| { eprintln!("send email: {error}"); UNAVAILABLE })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chinese_message_is_encoded_and_extra_headers_are_refused() {
        let message = build("a@example.com", "b@example.com", "驗證碼", "您的驗證碼為：123456".into()).unwrap();
        let raw = String::from_utf8(message.formatted()).unwrap();
        assert!(raw.is_ascii());
        assert!(raw.contains("To: b@example.com"));
        assert!(build("a@example.com", "b@example.com\r\nBcc: c@example.com", "x", "y".into()).is_err());
    }
}
