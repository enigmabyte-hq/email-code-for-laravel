//! Every address the crate accepts is one the framework's mailer sends to as it is.
//!
//! The crate refuses addresses the mailer would refuse, so that a code is never saved for an
//! address no email can reach, and writes international domains the way the mailer does, so the
//! address proven is the address mailed. The mailer's rules are the framework's, not this crate's,
//! so this test watches them: if an upgrade ever refused an address the crate accepts, it fails
//! here.

mod common;

use email_code_for_laravel::Email;
use laravel::mail::{self, Message};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::{Config, TestRunner};

async fn mail_to(address: &str) -> laravel::Result<()> {
    mail::to(address)
        .send(Message::new().subject("Your sign-in code").text("ABC123"))
        .await
        .map(|_| ())
}

/// Addresses people type, well-formed or not, in many scripts and with the punctuation that
/// mailers and databases treat specially.
fn typed() -> impl Strategy<Value = String> {
    let wild = "[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~() <>,;:\"\\[\\]\\\\-]{0,12}|\\PC{0,12}";
    let plausible_local = "[a-zA-Z0-9!#$%&'*+/=?^_`{|}~-]{1,10}(\\.[a-zA-Z0-9!#$%&'*+/=?^_`{|}~-]{1,10})?";
    let plausible_domain = "[a-zA-Z0-9äöüßéøåçñ一中ｅ-]{1,12}(\\.[a-zA-Z0-9äöüé-]{1,12})?";
    let local = prop_oneof![wild, plausible_local];
    let domain = prop_oneof![wild, plausible_domain];

    (local, domain, any::<bool>()).prop_map(|(local, domain, dotted)| {
        if dotted {
            format!("{local}@{domain}.test")
        } else {
            format!("{local}@{domain}")
        }
    })
}

#[laravel::test(app = common::create)]
async fn the_mailer_sends_to_every_address_the_crate_accepts() {
    // The control: the mailer does refuse what the crate refuses, so a pass below means something.
    assert!(mail_to("ada(comment)@example.test").await.is_err());
    assert!(Email::parse("ada(comment)@example.test").is_err());

    let mut runner = TestRunner::new(Config::default());
    let mut accepted = 0;
    for _ in 0..2_000 {
        let input = typed().new_tree(&mut runner).unwrap().current();
        let Ok(email) = Email::parse(&input) else { continue };
        accepted += 1;

        if let Err(error) = mail_to(email.as_str()).await {
            panic!(
                "{input:?} parsed as {:?}, which the mailer refused: {error:?}",
                email.as_str()
            );
        }
    }

    assert!(accepted > 100, "only {accepted} inputs parsed");
}
