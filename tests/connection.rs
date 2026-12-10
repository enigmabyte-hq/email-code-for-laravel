//! The challenges table on a connection of its own.
//!
//! The application's default connection here is a database that never gets the table, and
//! `EMAIL_CODE_CONNECTION` names a second connection that has it. So each method passes only if
//! it runs on the named connection, wherever it is called from.
//!
//! It is one test, because it works in the database itself and not in a per-test copy.

use email_code_for_laravel::{
    Challenge, Email, EmailCodeServiceProvider, EmailCodes, Issue, LinkRoutes, Purpose, Rejection, SubmittedLink,
    Verdict,
};
use laravel::config::database::ConnectionConfig;
use laravel::container::Inject;
use laravel::db;
use laravel::testing::prelude::*;

const CODES: &str = "codes";
const TABLE: &str = "email_code_challenges";
const LINK_ROUTE: &str = "/elsewhere/link/{token}";

fn sqlite(name: &str) -> String {
    format!(
        "sqlite://{}/target/tests-connection-{name}.sqlite?mode=rwc",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn create() -> Application {
    let with_the_table = std::env::var("DATABASE_URL").unwrap_or_else(|_| sqlite("codes"));

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DATABASE_URL", sqlite("default").as_str()),
            ("EMAIL_CODE_CONNECTION", CODES),
            ("EMAIL_CODE_LINKS", "true"),
            ("EMAIL_CODE_SEND_COOLDOWN", "0"),
            ("EMAIL_CODE_SENDS_PER_HOUR", "0"),
        ])
        .with_config(move |config, _| {
            config
                .database
                .add_connection(CODES, ConnectionConfig::new(with_the_table.clone()));
        })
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

/// How many challenges the named connection holds.
async fn held() -> u64 {
    db::using_connection(CODES, async { db::table(TABLE).count().await })
        .await
        .unwrap()
}

#[laravel::test]
async fn every_method_runs_on_the_configured_connection() {
    let app = create();
    app.command("migrate --database codes").await.assert_successful();
    let sign_in = Purpose::sign_in();
    let ada = Email::parse("elsewhere-ada@example.test").unwrap();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        db::using_connection(CODES, async { db::table(TABLE).delete().await })
            .await
            .unwrap();
        assert!(
            db::table(TABLE).count().await.is_err(),
            "the default connection has the table, so this test would show nothing"
        );

        // Sending, a wrong code and the right code.
        let challenge = sent(&codes, &ada).await;
        assert_eq!(held().await, 1);
        assert_eq!(
            codes.verify_code(&ada, &sign_in, "AAAAAA").await.unwrap(),
            Verdict::Rejected(Rejection::Wrong)
        );
        let verdict = codes
            .verify_code(&ada, &sign_in, challenge.code.expose())
            .await
            .unwrap();
        assert_eq!(verdict.accepted().unwrap(), ada);

        // A transaction open on the default connection is not one on the named connection, so a
        // code is checked inside it. A transaction on the named connection still isn't joined.
        let challenge = sent(&codes, &ada).await;
        let code = challenge.code.expose();
        let on_the_named = db::connection(CODES)
            .unwrap()
            .transaction(async |_| codes.verify_code(&ada, &sign_in, code).await)
            .await;
        assert!(
            on_the_named
                .unwrap_err()
                .to_string()
                .contains("inside a database transaction")
        );
        let on_the_default = db::transaction(async |_| codes.verify_code(&ada, &sign_in, code).await).await;
        assert!(on_the_default.unwrap().is_accepted());

        // The link's page, then the link through its route.
        let challenge = sent(&codes, &ada).await;
        let link = challenge.link.as_ref().unwrap().expose();
        assert_eq!(codes.link_email(link, &sign_in).await.unwrap(), Some(ada.clone()));
        let uri = LINK_ROUTE.replace("{token}", link);
        assert_eq!(app.post(uri.as_str()).await.text(), "accepted");
        assert_eq!(app.post(uri.as_str()).await.text(), "rejected");

        // Forgetting one address, then purging what has expired, by the service and by the command.
        let grace = Email::parse("elsewhere-grace@example.test").unwrap();
        sent(&codes, &grace).await;
        assert_eq!(held().await, 4);
        assert_eq!(codes.forget(&ada, &sign_in).await.unwrap(), 3);
        assert_eq!(held().await, 1);

        sent(&codes, &ada).await;
        app.travel(901.seconds());
        assert_eq!(codes.purge().await.unwrap(), 2);
        sent(&codes, &ada).await;
        app.travel(901.seconds());
        app.command("email-code:purge").await.assert_successful();
        assert_eq!(held().await, 0);
    })
    .await;
}
