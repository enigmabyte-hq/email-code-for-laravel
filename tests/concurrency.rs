//! Racing requests on separate database connections.
//!
//! The other tests each run inside one transaction on one connection, so they can't show what
//! happens when two requests arrive together. This one commits a challenge and then lets many
//! guesses and redemptions race, each in a transaction and on a connection of its own.
//!
//! It is one test, because it works in the database itself and not in a per-test copy.

use email_code_for_laravel::{
    Challenge, Email, EmailCodeServiceProvider, EmailCodes, Issue, LinkRoutes, Purpose, SubmittedLink, Verdict,
};
use laravel::container::Inject;
use laravel::db;
use laravel::testing::prelude::*;

const RACERS: usize = 12;
const ROUNDS: usize = 15;

fn create() -> Application {
    let sqlite = concat!(
        "sqlite://",
        env!("CARGO_MANIFEST_DIR"),
        "/target/tests-concurrency.sqlite?mode=rwc"
    );
    let database = std::env::var("DATABASE_URL").unwrap_or_else(|_| sqlite.to_owned());

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", database.as_str()),
            ("EMAIL_CODE_LINKS", "true"),
            ("EMAIL_CODE_SEND_COOLDOWN", "0"),
            ("EMAIL_CODE_SENDS_PER_HOUR", "0"),
        ])
        .with_providers(|providers| {
            providers.add(EmailCodeServiceProvider);
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post_link(LINK_ROUTE, redeem_link);
            });
        })
        .create()
}

const LINK_ROUTE: &str = "/race/link/{token}";

async fn redeem_link(link: SubmittedLink, codes: Inject<EmailCodes>) -> laravel::Result<&'static str> {
    Ok(if codes.verify_link(&link, &Purpose::sign_in()).await?.is_accepted() {
        "accepted"
    } else {
        "rejected"
    })
}

async fn sent(codes: &EmailCodes, email: &Email) -> Challenge {
    match codes.issue(email, &Purpose::sign_in()).await.unwrap() {
        Issue::Sent(challenge) => challenge,
        Issue::Throttled(wait) => panic!("throttled although the send limits are off: {wait:?}"),
    }
}

async fn all<T>(racers: impl IntoIterator<Item = impl Future<Output = T>>) -> Vec<T> {
    let mut racers: Vec<_> = racers.into_iter().map(Box::pin).collect();
    let mut outcomes: Vec<Option<T>> = racers.iter().map(|_| None).collect();

    std::future::poll_fn(|context| {
        let mut waiting = false;
        for (racer, outcome) in racers.iter_mut().zip(&mut outcomes) {
            if outcome.is_none() {
                match racer.as_mut().poll(context) {
                    std::task::Poll::Ready(value) => *outcome = Some(value),
                    std::task::Poll::Pending => waiting = true,
                }
            }
        }
        if waiting {
            std::task::Poll::Pending
        } else {
            std::task::Poll::Ready(())
        }
    })
    .await;

    outcomes.into_iter().map(Option::unwrap).collect()
}

async fn attempts(email: &Email) -> i64 {
    db::table("email_code_challenges")
        .filter(db::col("email").eq(email.as_str()))
        .order_by(db::col("id").desc())
        .value::<i64>("attempts")
        .await
        .unwrap()
        .unwrap()
}

#[laravel::test]
async fn racing_requests_get_no_extra_guesses_and_one_redemption() {
    let app = create();
    app.command("migrate").await.assert_successful();
    let sign_in = Purpose::sign_in();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let max_attempts = i64::from(codes.config().max_attempts);
        db::table("email_code_challenges").delete().await.unwrap();

        for round in 0..ROUNDS {
            // The right code, typed by many requests at once, signs in exactly one of them.
            let email = Email::parse(&format!("same-code-{round}@example.test")).unwrap();
            let challenge = sent(&codes, &email).await;
            let code = challenge.code.expose();
            let verdicts = all((0..RACERS).map(|_| codes.verify_code(&email, &sign_in, code))).await;
            let accepted = verdicts
                .iter()
                .filter(|verdict| verdict.as_ref().unwrap().is_accepted())
                .count();
            assert_eq!(accepted, 1, "round {round}: {verdicts:?}");

            // The link, opened by many requests at once, signs in exactly one of them.
            let email = Email::parse(&format!("same-link-{round}@example.test")).unwrap();
            let challenge = sent(&codes, &email).await;
            let uri = LINK_ROUTE.replace("{token}", challenge.link.as_ref().unwrap().expose());
            let answers = all((0..RACERS).map(|_| async { app.post(uri.as_str()).await.text() })).await;
            let accepted = answers.iter().filter(|answer| *answer == "accepted").count();
            assert_eq!(accepted, 1, "round {round}: {answers:?}");
            assert!(
                answers
                    .iter()
                    .all(|answer| answer == "accepted" || answer == "rejected")
            );

            // Emails requested at once for one address leave one open link: the newest challenge's.
            let email = Email::parse(&format!("same-address-{round}@example.test")).unwrap();
            let challenges = all((0..RACERS).map(|_| sent(&codes, &email))).await;
            let mut shown = 0;
            let mut accepted = 0;
            for challenge in &challenges {
                let link = challenge.link.as_ref().unwrap().expose();
                shown += usize::from(codes.link_email(link, &sign_in).await.unwrap().is_some());
                accepted += usize::from(app.post(LINK_ROUTE.replace("{token}", link)).await.text() == "accepted");
            }
            assert_eq!((shown, accepted), (1, 1), "round {round}");

            // Many wrong guesses at once are all counted, and no more are let through than allowed.
            let email = Email::parse(&format!("guesses-{round}@example.test")).unwrap();
            let challenge = sent(&codes, &email).await;
            let verdicts = all((0..RACERS).map(|_| codes.verify_code(&email, &sign_in, "AAAAAA"))).await;
            assert!(verdicts.iter().all(|verdict| !verdict.as_ref().unwrap().is_accepted()));
            assert_eq!(attempts(&email).await, max_attempts, "round {round}");
            let late = codes
                .verify_code(&email, &sign_in, challenge.code.expose())
                .await
                .unwrap();
            assert!(
                matches!(late, Verdict::Rejected(_)),
                "round {round}: the right code worked after lockout"
            );

            // The right code racing wrong ones: it wins at most once, and never after the limit.
            let email = Email::parse(&format!("mixed-{round}@example.test")).unwrap();
            let challenge = sent(&codes, &email).await;
            let code = challenge.code.expose();
            let typed = (0..RACERS).map(|racer| if racer % 4 == 0 { code } else { "AAAAAA" });
            let verdicts = all(typed.map(|typed| codes.verify_code(&email, &sign_in, typed))).await;
            let accepted = verdicts
                .iter()
                .filter(|verdict| verdict.as_ref().unwrap().is_accepted())
                .count();
            assert!(accepted <= 1, "round {round}: {verdicts:?}");
            assert!(attempts(&email).await <= max_attempts, "round {round}");
        }

        db::table("email_code_challenges").delete().await.unwrap();
    })
    .await;
}
