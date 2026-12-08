//! The package inside a Laravel for Rust application: provider, migration, service, clock and command.
//!
//! Runs on SQLite unless `DATABASE_URL` names another database, as CI does for PostgreSQL.

mod common;

use email_code_for_laravel::{
    DatabaseStore, Email, EmailCodeConfig, EmailCodeServiceProvider, EmailCodes, Engine, Issue, Purpose, Rejection,
    Verdict,
};
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::TestRunner;

fn configure() -> ApplicationBuilder {
    let database = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
        concat!(
            "sqlite://",
            env!("CARGO_MANIFEST_DIR"),
            "/target/package-tests.sqlite?mode=rwc"
        )
        .to_owned()
    });

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", database)
        .with_providers(|providers| {
            providers.add(EmailCodeServiceProvider);
        })
        .refresh_database()
}

fn create() -> Application {
    configure().create()
}

fn ada() -> Email {
    Email::parse(" Ada@Example.test ").unwrap()
}

async fn send(codes: &EmailCodes, email: &Email) -> email_code_for_laravel::Challenge {
    match codes.issue(email, &Purpose::sign_in()).await.unwrap() {
        Issue::Sent(challenge) => challenge,
        Issue::Throttled { .. } => panic!("the challenge was throttled"),
    }
}

fn rejected(reason: Rejection) -> Verdict {
    Verdict::Rejected(reason)
}

#[laravel::test(app = create)]
async fn a_code_signs_in_once_and_only_its_hash_is_stored(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let sign_in = Purpose::sign_in();
    let challenge = send(&codes, &ada()).await;

    assert!(challenge.link.is_none());
    let stored = db::query!("SELECT email, code_hash FROM email_code_challenges")
        .select()
        .await?;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].try_get::<String>("email")?, "ada@example.test");
    let hash: String = stored[0].try_get("code_hash")?;
    assert_eq!(hash.len(), 64);
    assert!(!hash.contains(challenge.code.expose()));

    let typed = format!(" {} ", challenge.code.expose().to_lowercase());
    let verdict = codes.verify_code(&ada(), &sign_in, &typed).await?;
    assert_eq!(
        verdict,
        Verdict::Accepted {
            email: ada(),
            purpose: sign_in.clone()
        }
    );

    assert_eq!(
        codes.verify_code(&ada(), &sign_in, &typed).await?,
        rejected(Rejection::AlreadyUsed)
    );
    assert_eq!(
        db::query!("SELECT COUNT(*) FROM email_code_challenges WHERE code_hash IS NOT NULL")
            .scalar::<i64>()
            .await?,
        Some(0)
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn a_code_is_only_good_for_its_own_address_and_purpose(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let challenge = send(&codes, &ada()).await;
    let code = challenge.code.expose();
    let grace = Email::parse("grace@example.test").unwrap();
    let deleting = Purpose::new("delete-account").unwrap();

    assert_eq!(
        codes.verify_code(&grace, &Purpose::sign_in(), code).await?,
        rejected(Rejection::NoChallenge)
    );
    assert_eq!(
        codes.verify_code(&ada(), &deleting, code).await?,
        rejected(Rejection::NoChallenge)
    );
    assert!(
        codes
            .verify_code(&ada(), &Purpose::sign_in(), code)
            .await?
            .is_accepted()
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn five_wrong_codes_burn_the_challenge(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let sign_in = Purpose::sign_in();
    let challenge = send(&codes, &ada()).await;

    for _ in 0..5 {
        assert_eq!(
            codes.verify_code(&ada(), &sign_in, "not it").await?,
            rejected(Rejection::Wrong)
        );
    }

    let right = challenge.code.expose();
    assert_eq!(
        codes.verify_code(&ada(), &sign_in, right).await?,
        rejected(Rejection::LockedOut)
    );

    Ok(())
}

#[laravel::test(app = create)]
async fn codes_expire_on_the_applications_clock(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let challenge = send(&codes, &ada()).await;

    app.travel(15.minutes());

    let verdict = codes
        .verify_code(&ada(), &Purpose::sign_in(), challenge.code.expose())
        .await?;
    assert_eq!(verdict, rejected(Rejection::Expired));

    Ok(())
}

#[laravel::test(app = create)]
async fn a_second_email_waits_for_the_cooldown_and_replaces_the_first(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let sign_in = Purpose::sign_in();
    app.freeze_time();
    let first = send(&codes, &ada()).await;

    app.travel(29.seconds());
    assert!(matches!(
        codes.issue(&ada(), &sign_in).await?,
        Issue::Throttled { retry_after: 1, .. }
    ));

    app.travel(1.second());
    let second = send(&codes, &ada()).await;

    assert_eq!(
        codes.verify_code(&ada(), &sign_in, first.code.expose()).await?,
        rejected(Rejection::Wrong)
    );
    assert!(
        codes
            .verify_code(&ada(), &sign_in, second.code.expose())
            .await?
            .is_accepted()
    );

    Ok(())
}

#[laravel::test]
async fn a_link_signs_in_once_and_closes_the_code() -> laravel::Result<()> {
    let app = configure().with_env("EMAIL_CODE_LINKS", "true").create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let challenge = send(&codes, &ada()).await;
        let link = challenge.link.expect("links are on");

        let verdict = codes.verify_link(link.expose()).await?;
        assert_eq!(
            verdict,
            Verdict::Accepted {
                email: ada(),
                purpose: Purpose::sign_in()
            }
        );

        assert_eq!(codes.verify_link(link.expose()).await?, rejected(Rejection::Wrong));
        assert_eq!(
            codes
                .verify_code(&ada(), &Purpose::sign_in(), challenge.code.expose())
                .await?,
            rejected(Rejection::AlreadyUsed)
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn the_code_and_link_can_each_work_once() -> laravel::Result<()> {
    let app = configure()
        .with_envs([("EMAIL_CODE_LINKS", "true"), ("EMAIL_CODE_EACH_SECRET_ONCE", "true")])
        .create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let challenge = send(&codes, &ada()).await;
        let link = challenge.link.expect("links are on");

        assert!(codes.verify_link(link.expose()).await?.is_accepted());
        assert!(
            codes
                .verify_code(&ada(), &Purpose::sign_in(), challenge.code.expose())
                .await?
                .is_accepted()
        );
        assert!(!codes.verify_link(link.expose()).await?.is_accepted());

        Ok(())
    })
    .await
}

#[laravel::test]
async fn guessable_settings_stop_the_application_from_booting() {
    let error = configure()
        .with_envs([("EMAIL_CODE_ALPHABET", "0123456789"), ("EMAIL_CODE_LENGTH", "6")])
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(error.contains("the code can be guessed"), "{error}");
}

#[laravel::test]
async fn settings_can_be_overridden_in_the_application() {
    let app = configure()
        .with_config(|config, _| {
            config.section_mut::<EmailCodeConfig>().code_length = 8;
        })
        .create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;

        assert_eq!(send(&codes, &ada()).await.code.expose().len(), 8);
    })
    .await;
}

#[laravel::test(app = create)]
async fn the_purge_command_deletes_only_old_challenges(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    send(&codes, &ada()).await;

    app.travel(59.minutes());
    send(&codes, &Email::parse("grace@example.test").unwrap()).await;
    app.travel(2.minutes());

    app.command("email-code:purge")
        .await
        .assert_successful()
        .assert_error_output_contains("Deleted 1 old");
    assert_eq!(
        db::query!("SELECT email FROM email_code_challenges")
            .select_as::<String>()
            .await?,
        ["grace@example.test"]
    );

    Ok(())
}

/// The model-based test again, this time through the SQL the package really runs.
#[laravel::test(app = create)]
async fn the_database_store_agrees_with_the_model(_app: Application) -> laravel::Result<()> {
    let mut runner = TestRunner::deterministic();
    let cases = (common::policies(), common::steps());

    for case in 0..60 {
        let (policy, steps) = cases.new_tree(&mut runner).unwrap().current();
        db::query!("DELETE FROM email_code_challenges").delete().await?;

        let engine = Engine::new(DatabaseStore, common::hasher(), policy.clone()).unwrap();
        if let Err(disagreement) = common::play(&engine, &steps).await {
            panic!("case {case}: {disagreement}\npolicy: {policy:#?}\nsteps: {steps:#?}");
        }
    }

    Ok(())
}
