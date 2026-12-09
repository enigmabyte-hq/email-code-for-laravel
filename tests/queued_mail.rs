//! A sign-in email that waits in the queue must not show its code or link to anyone who can read
//! the queue table.
//!
//! The README tells applications to queue the email itself, because Laravel for Rust renders a
//! queued email and stores it encrypted. That is the framework's behaviour, not this crate's, so
//! this test watches it: if an upgrade ever stored queued mail in the clear, it fails here.
//!
//! Runs on SQLite unless `DATABASE_URL` names another database, as CI does for PostgreSQL, MySQL
//! and MariaDB.

mod common;

use email_code_for_laravel::{Challenge, Email, EmailCodes, Issue, Purpose};
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::mail::{self, Mailable, Message};
use laravel::queue::{Queueable, job};
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::{Config, TestRunner};

laravel::db::migrations!(fn queue_tables = "tests/migrations");

/// An application whose queue is the real `jobs` table. Tests otherwise run jobs on the spot.
fn configure() -> ApplicationBuilder {
    common::configure()
        .with_envs([
            ("QUEUE_CONNECTION", "database"),
            ("EMAIL_CODE_LINKS", "true"),
            ("EMAIL_CODE_SEND_COOLDOWN", "0"),
            ("EMAIL_CODE_SENDS_PER_HOUR", "0"),
        ])
        .with_migrations(queue_tables())
}

/// The sign-in email, holding the secrets as the crate's own types.
struct SignInEmail {
    challenge: Challenge,
}

impl Mailable for SignInEmail {
    fn build(&self) -> laravel::Result<Message> {
        let link = self.challenge.link.as_ref().expect("links are on");

        Ok(Message::new().subject("Your sign-in code").text(format!(
            "Your code is {}. Or open https://app.example.test/login/link/{}",
            self.challenge.code.expose(),
            link.expose()
        )))
    }
}

/// A job of the kind the crate's types refuse to be part of: it carries text of its own.
#[derive(Queueable)]
struct PlainJob {
    text: String,
}

#[job]
impl PlainJob {
    async fn handle(self) -> laravel::Result<()> {
        std::future::ready(Ok(())).await
    }
}

/// What each waiting job would show someone reading the queue table: its stored payload.
async fn queue_table() -> Vec<String> {
    db::query!("SELECT payload FROM jobs ORDER BY id")
        .select()
        .await
        .unwrap()
        .iter()
        .map(|row| row.try_get::<String>("payload").unwrap())
        .collect()
}

/// Standard base64, decoded when `text` is that and nothing else.
fn base64(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let digits = text.trim_end_matches('=');
    if digits.is_empty() || !text.len().is_multiple_of(4) || text.len() - digits.len() > 2 {
        return None;
    }

    let (mut bytes, mut bits, mut held) = (Vec::new(), 0_u32, 0);
    for digit in digits.bytes() {
        bits = (bits << 6) | u32::try_from(ALPHABET.iter().position(|&known| known == digit)?).unwrap();
        held += 6;
        if held >= 8 {
            held -= 8;
            bytes.push(u8::try_from((bits >> held) & 0xff).unwrap());
        }
    }

    Some(bytes)
}

/// Every piece of text someone could read out of a stored payload without a key: the payload,
/// each string inside it, and whatever those strings are once any base64 around them comes off.
fn readable(payload: &str) -> Vec<String> {
    fn strings(value: &serde_json::Value, found: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text) => found.push(text.clone()),
            serde_json::Value::Array(values) => values.iter().for_each(|value| strings(value, found)),
            serde_json::Value::Object(fields) => fields.values().for_each(|value| strings(value, found)),
            _ => {}
        }
    }

    let mut found = vec![payload.to_owned()];
    let mut next = 0;
    while let Some(text) = found.get(next).cloned() {
        if let Ok(value) = serde_json::from_str(&text) {
            strings(&value, &mut found);
        }
        if let Some(decoded) = base64(&text).and_then(|bytes| String::from_utf8(bytes).ok()) {
            found.push(decoded);
        }
        next += 1;
    }

    found
}

#[test]
fn text_wrapped_in_base64_and_json_counts_as_readable() {
    // "plain" in base64, inside JSON, in base64 again.
    let wrapped = r#"{"data":{"email":"eyJ2YWx1ZSI6ImNHeGhhVzQ9In0="}}"#;

    assert!(readable(wrapped).contains(&"plain".to_owned()));
}

/// Whatever the code's length, a queued sign-in email leaves neither the code nor the link token
/// readable in the queue table, not even under base64, while a plain job's text is readable
/// there. The second half shows that the first is looking in the right place.
#[laravel::test]
async fn a_queued_email_does_not_show_its_code_or_link_in_the_queue_table() {
    let app = configure().create();
    let mut runner = TestRunner::new(Config::default());
    let lengths = 6_usize..=32;

    app.scope(async || {
        let service = app.resolve::<EmailCodes>().await;
        let email = Email::parse("ada@example.test").unwrap();

        for case in 0..25 {
            let code_length = lengths.new_tree(&mut runner).unwrap().current();
            let mut settings = service.config().clone();
            settings.code_length = code_length;
            let codes = service.with_config(settings).unwrap();
            db::table("jobs").delete().await.unwrap();

            let Issue::Sent(challenge) = codes.issue(&email, &Purpose::sign_in()).await.unwrap() else {
                panic!("throttled although the send limits are off");
            };
            let code = challenge.code.expose().to_owned();
            let link = challenge.link.as_ref().expect("links are on").expose().to_owned();
            let marker = format!("plain-{}", laravel::str::random(24));

            mail::to(email.as_str()).queue(SignInEmail { challenge }).await.unwrap();
            let queued = queue_table().await;
            assert_eq!(queued.len(), 1, "case {case}: the email is waiting in the queue");
            let shown = readable(&queued[0]);
            assert!(
                !shown.iter().any(|text| text.contains(&code)),
                "case {case}: the code is readable in the queue table"
            );
            assert!(
                !shown.iter().any(|text| text.contains(&link)),
                "case {case}: the link token is readable in the queue table"
            );

            PlainJob { text: marker.clone() }.dispatch().await.unwrap();
            let queued = queue_table().await;
            assert_eq!(queued.len(), 2, "case {case}: the plain job is waiting too");
            assert!(
                readable(&queued[1]).iter().any(|text| text.contains(&marker)),
                "case {case}: a plain job's text should be readable, or this test proves nothing"
            );
        }
    })
    .await;
}
