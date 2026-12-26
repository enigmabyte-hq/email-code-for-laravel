//! The package inside a Laravel for Rust application: provider, migration, service, clock and command.
//!
//! Runs on SQLite unless `DATABASE_URL` names another database, as CI does for PostgreSQL, MySQL
//! and MariaDB.

mod common;

use common::{configure, create};
use email_code_for_laravel::{
    CodeRules, Email, EmailCodeConfig, EmailCodes, Issue, Limits, Purpose, Rejection, Verdict,
};
use laravel::db;
use laravel::testing::prelude::*;

fn ada() -> Email {
    Email::parse(" Ada@Example.test ").unwrap()
}

async fn send(codes: &EmailCodes, email: &Email) -> email_code_for_laravel::Challenge {
    match codes.issue(email, &Purpose::sign_in()).await.unwrap() {
        Issue::Sent(challenge) => challenge,
        Issue::Throttled(_) => panic!("the challenge was throttled"),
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
    assert_eq!(common::accepted(verdict), Some((ada(), sign_in)));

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
    let deleting = Purpose::from_static("delete-account");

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
async fn a_verified_address_equals_only_the_address_it_was_checked_for(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let code = send(&codes, &ada()).await.code;
    let Verdict::Accepted { email: verified, .. } =
        codes.verify_code(&ada(), &Purpose::sign_in(), code.expose()).await?
    else {
        panic!("the code was rejected");
    };
    let grace = Email::parse("grace@example.test").unwrap();

    assert_eq!(verified, ada());
    assert_eq!(ada(), verified);
    assert_ne!(verified, grace);
    assert_ne!(grace, verified);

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
    let Issue::Throttled(wait) = codes.issue(&ada(), &sign_in).await? else {
        panic!("a second email went out inside the cooldown")
    };
    assert_eq!(wait.retry_after(), 1.second());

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

#[laravel::test(app = create)]
async fn an_address_gets_five_emails_an_hour_and_others_are_unaffected(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let sign_in = Purpose::sign_in();
    app.freeze_time();

    for _ in 0..5 {
        send(&codes, &ada()).await;
        app.travel(31.second());
    }

    assert!(matches!(codes.issue(&ada(), &sign_in).await?, Issue::Throttled(_)));
    assert_eq!(
        db::query!("SELECT COUNT(*) FROM email_code_challenges")
            .scalar::<i64>()
            .await?,
        Some(5)
    );
    send(&codes, &Email::parse("grace@example.test").unwrap()).await;
    let deleting = Purpose::from_static("delete-account");
    assert!(matches!(codes.issue(&ada(), &deleting).await?, Issue::Sent(_)));

    Ok(())
}

#[laravel::test]
async fn the_send_limits_can_be_turned_off() {
    let app = configure()
        .with_envs([("EMAIL_CODE_SEND_COOLDOWN", "0"), ("EMAIL_CODE_SENDS_PER_HOUR", "0")])
        .create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;

        for _ in 0..20 {
            send(&codes, &ada()).await;
        }
    })
    .await;
}

#[laravel::test]
async fn a_link_signs_in_once_and_closes_the_code() -> laravel::Result<()> {
    let app = configure().with_env("EMAIL_CODE_LINKS", "true").create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let challenge = send(&codes, &ada()).await;
        let link = challenge.link.expect("links are on");

        let sign_in = Purpose::sign_in();
        assert_eq!(
            common::post_link(&app, &codes, &sign_in, link.expose()).await,
            Some((ada(), sign_in))
        );
        assert_eq!(common::post_link(&app, &codes, &sign_in, link.expose()).await, None);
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

/// A link is found by a keyed hash of its token and the purpose it was sent for, so it is good
/// for that purpose alone, whatever the row's `purpose` column is made to say.
#[laravel::test]
async fn a_link_is_only_good_for_the_purpose_it_was_sent_for() -> laravel::Result<()> {
    let app = configure().with_env("EMAIL_CODE_LINKS", "true").create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let sign_in = Purpose::sign_in();
        let link = send(&codes, &ada()).await.link.expect("links are on");

        assert_eq!(codes.link_email(link.expose(), &DELETING).await?, None);
        assert_eq!(common::post_link(&app, &codes, &DELETING, link.expose()).await, None);
        assert_eq!(codes.link_email(link.expose(), &sign_in).await?, Some(ada()));

        db::table("email_code_challenges")
            .update(db::values! { purpose: DELETING.as_str() })
            .await?;
        for purpose in [DELETING, sign_in] {
            assert_eq!(codes.link_email(link.expose(), &purpose).await?, None);
            assert_eq!(common::post_link(&app, &codes, &purpose, link.expose()).await, None);
        }

        db::table("email_code_challenges")
            .update(db::values! { purpose: sign_in.as_str() })
            .await?;
        assert_eq!(
            common::post_link(&app, &codes, &sign_in, link.expose()).await,
            Some((ada(), sign_in))
        );

        Ok(())
    })
    .await
}

/// Only the newest challenge's link is open. Two emails requested at the same moment can each
/// be saved without closing the other, which is the state this test puts the table in: the
/// earlier link is then neither shown nor redeemed, and the newer one works.
#[laravel::test]
async fn only_the_newest_challenges_link_is_open() -> laravel::Result<()> {
    let app = configure()
        .with_envs([("EMAIL_CODE_LINKS", "true"), ("EMAIL_CODE_SEND_COOLDOWN", "0")])
        .create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let sign_in = Purpose::sign_in();
        let earlier = send(&codes, &ada()).await.link.expect("links are on");
        let saved: Option<String> = db::table("email_code_challenges").value("link_hash").await?.flatten();
        let saved = saved.expect("the link's hash is stored");
        let grace = Email::parse("grace@example.test").unwrap();
        let unrelated = send(&codes, &grace).await.link.expect("links are on");
        let newer = send(&codes, &ada()).await.link.expect("links are on");

        // As if the newer email had been saved without seeing the earlier one.
        db::table("email_code_challenges")
            .filter(db::col("email").eq("ada@example.test") & db::col("link_hash").is_null())
            .update(db::values! { link_hash: saved.as_str() })
            .await?;

        assert_eq!(codes.link_email(earlier.expose(), &sign_in).await?, None);
        assert_eq!(common::post_link(&app, &codes, &sign_in, earlier.expose()).await, None);
        assert_eq!(codes.link_email(newer.expose(), &sign_in).await?, Some(ada()));
        assert_eq!(
            common::post_link(&app, &codes, &sign_in, newer.expose()).await,
            Some((ada(), sign_in))
        );
        // Another address's newer challenge doesn't close this one's, and the other way round.
        assert_eq!(
            common::post_link(&app, &codes, &sign_in, unrelated.expose()).await,
            Some((grace, sign_in))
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

        let sign_in = Purpose::sign_in();
        assert!(common::post_link(&app, &codes, &sign_in, link.expose()).await.is_some());
        assert!(
            codes
                .verify_code(&ada(), &Purpose::sign_in(), challenge.code.expose())
                .await?
                .is_accepted()
        );
        assert_eq!(common::post_link(&app, &codes, &sign_in, link.expose()).await, None);

        Ok(())
    })
    .await
}

#[laravel::test]
async fn a_new_email_closes_a_link_whose_code_was_already_used() -> laravel::Result<()> {
    let app = configure()
        .with_envs([
            ("EMAIL_CODE_LINKS", "true"),
            ("EMAIL_CODE_EACH_SECRET_ONCE", "true"),
            ("EMAIL_CODE_SEND_COOLDOWN", "0"),
        ])
        .create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let first = send(&codes, &ada()).await;
        let (code, link) = (first.code.expose(), first.link.as_ref().expect("links are on"));

        assert!(
            codes
                .verify_code(&ada(), &Purpose::sign_in(), code)
                .await?
                .is_accepted()
        );
        send(&codes, &ada()).await;

        assert_eq!(
            common::post_link(&app, &codes, &Purpose::sign_in(), link.expose()).await,
            None
        );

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

/// The limits count too: six characters are enough for the wrong codes the default limits allow
/// an address in a day, and not for what a much higher send limit allows with the daily limit off.
#[laravel::test]
async fn limits_that_allow_too_many_wrong_codes_a_day_stop_the_application_from_booting() {
    let boot = async |sends_per_hour: &str| {
        configure()
            .with_envs([
                ("EMAIL_CODE_SENDS_PER_HOUR", sends_per_hour),
                ("EMAIL_CODE_WRONG_CODES_PER_DAY", "0"),
            ])
            .create()
            .boot()
            .await
    };

    boot("5").await.expect("the default send limit boots");
    let error = boot("100000").await.expect_err("booting should fail").to_string();

    assert!(error.contains("about 12000000 wrong codes a day"), "{error}");
    assert!(error.contains("EMAIL_CODE_LENGTH to at least 9"), "{error}");
}

#[laravel::test]
async fn limits_that_allow_too_many_wrong_codes_a_day_for_one_purpose_stop_the_application_from_booting() {
    let error = configure()
        .with_config(|config, _| {
            let mut limits = Limits::DEFAULT;
            limits.wrong_codes_per_day = 1_000;
            limits.sends_per_hour = 0;
            config.section_mut::<EmailCodeConfig>().purpose(DELETING).limits = Some(limits);
        })
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(error.contains("about 1000 wrong codes a day"), "{error}");
}

const DELETING: Purpose = Purpose::from_static("delete-account");

/// A purpose with settings of its own is sent and checked under them, and other purposes keep
/// the application's.
#[laravel::test]
async fn a_purpose_can_have_settings_of_its_own() -> laravel::Result<()> {
    const LONGER: CodeRules<'static> = CodeRules {
        alphabet: "0123456789",
        code_length: 9,
        max_attempts: 1,
    }
    .checked();
    const SHORTER: Limits = Limits {
        ttl: 120,
        send_cooldown: 0,
        ..Limits::DEFAULT
    }
    .checked();

    let app = configure()
        .with_config(|config, _| {
            let deleting = config.section_mut::<EmailCodeConfig>().purpose(DELETING);
            deleting.rules = Some(LONGER);
            deleting.limits = Some(SHORTER);
            deleting.links = Some(true);
        })
        .create();

    app.freeze_time();
    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let now = common::seconds_now();

        let signing_in = send(&codes, &ada()).await;
        assert_eq!(signing_in.code.expose().len(), 6);
        assert!(signing_in.link.is_none());
        assert_eq!(signing_in.expires_at.as_second(), now + 900);

        let Issue::Sent(deleting) = codes.issue(&ada(), &DELETING).await? else {
            panic!("the challenge was throttled")
        };
        assert_eq!(deleting.code.expose().len(), 9);
        assert!(deleting.code.expose().bytes().all(|c| c.is_ascii_digit()));
        assert!(deleting.link.is_some());
        assert_eq!(deleting.expires_at.as_second(), now + 120);

        // One wrong code burns the challenge for deleting, and signing in still has its five.
        assert_eq!(
            codes.verify_code(&ada(), &DELETING, "000000000").await?,
            rejected(Rejection::Wrong)
        );
        assert_eq!(
            codes.verify_code(&ada(), &DELETING, deleting.code.expose()).await?,
            rejected(Rejection::LockedOut)
        );
        assert_eq!(
            codes.verify_code(&ada(), &Purpose::sign_in(), "AAAAAA").await?,
            rejected(Rejection::Wrong)
        );
        assert!(
            codes
                .verify_code(&ada(), &Purpose::sign_in(), signing_in.code.expose())
                .await?
                .is_accepted()
        );

        // No cooldown for deleting, and the right nine digits work.
        let Issue::Sent(again) = codes.issue(&ada(), &DELETING).await? else {
            panic!("the challenge was throttled")
        };
        assert!(
            codes
                .verify_code(&ada(), &DELETING, again.code.expose())
                .await?
                .is_accepted()
        );

        Ok(())
    })
    .await
}

#[laravel::test]
async fn guessable_settings_for_one_purpose_stop_the_application_from_booting() {
    let error = configure()
        .with_config(|config, _| {
            config.section_mut::<EmailCodeConfig>().purpose(DELETING).rules = Some(CodeRules {
                alphabet: "0123456789",
                code_length: 6,
                max_attempts: 5,
            });
        })
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(error.contains("the code can be guessed"), "{error}");
}

/// A challenge keeps the attempts it was sent with when the settings change before it is checked.
#[laravel::test(app = create)]
async fn a_challenge_keeps_the_limit_it_was_sent_with(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let challenge = send(&codes, &ada()).await;
    assert_eq!(codes.config().max_attempts, 5);
    db::query!("UPDATE email_code_challenges SET max_attempts = 2")
        .update()
        .await?;

    for _ in 0..2 {
        assert_eq!(
            codes.verify_code(&ada(), &Purpose::sign_in(), "AAAAAA").await?,
            rejected(Rejection::Wrong)
        );
    }
    assert_eq!(
        codes
            .verify_code(&ada(), &Purpose::sign_in(), challenge.code.expose())
            .await?,
        rejected(Rejection::LockedOut)
    );

    Ok(())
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

        assert_eq!(codes.config().code_length, 8);
        assert_eq!(send(&codes, &ada()).await.code.expose().len(), 8);
    })
    .await;
}

#[laravel::test(app = create)]
async fn the_purge_command_deletes_only_expired_challenges(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    send(&codes, &ada()).await;

    app.travel(14.minutes());
    send(&codes, &Email::parse("grace@example.test").unwrap()).await;
    app.travel(1.minute());

    app.command("email-code:purge")
        .await
        .assert_successful()
        .assert_error_output_contains("Deleted 1 expired");
    assert_eq!(
        db::query!("SELECT email FROM email_code_challenges")
            .select_as::<String>()
            .await?,
        ["grace@example.test"]
    );

    Ok(())
}

/// A challenge sent before the release that records each challenge's limit has none, and keeps
/// the limit of the service that checks it.
#[laravel::test(app = create)]
async fn a_challenge_from_before_its_limit_was_recorded_uses_the_service_limit(
    app: Application,
) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let challenge = send(&codes, &ada()).await;
    db::query!("UPDATE email_code_challenges SET max_attempts = NULL")
        .statement()
        .await?;

    for _ in 0..codes.config().max_attempts {
        assert_eq!(
            codes.verify_code(&ada(), &Purpose::sign_in(), "AAAAAA").await?,
            rejected(Rejection::Wrong)
        );
    }
    assert_eq!(
        codes
            .verify_code(&ada(), &Purpose::sign_in(), challenge.code.expose())
            .await?,
        rejected(Rejection::LockedOut)
    );

    Ok(())
}

async fn attempts_counted() -> laravel::Result<Option<i64>> {
    db::query!("SELECT attempts FROM email_code_challenges ORDER BY id DESC LIMIT 1")
        .scalar::<i64>()
        .await
}

/// A code is checked in a transaction of the crate's own, so that a wrong code stays counted
/// whatever the caller does next. Inside a transaction of the caller's it isn't checked at all.
#[laravel::test(app = create)]
async fn a_code_is_not_checked_inside_the_callers_transaction(app: Application) -> laravel::Result<()> {
    let codes = app.resolve::<EmailCodes>().await;
    let sign_in = Purpose::sign_in();
    let challenge = send(&codes, &ada()).await;

    for typed in ["not it", challenge.code.expose()] {
        let error = db::transaction(async |_| codes.verify_code(&ada(), &sign_in, typed).await)
            .await
            .expect_err("the code was checked inside a transaction")
            .to_string();
        assert!(error.contains("EMAIL_CODE_JOIN_TRANSACTIONS"), "{error}");
    }

    assert_eq!(attempts_counted().await?, Some(0));
    assert!(
        codes
            .verify_code(&ada(), &sign_in, challenge.code.expose())
            .await?
            .is_accepted()
    );

    Ok(())
}

#[laravel::test]
async fn an_application_can_let_code_checks_join_its_transactions() -> laravel::Result<()> {
    let app = configure().with_env("EMAIL_CODE_JOIN_TRANSACTIONS", "true").create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let sign_in = Purpose::sign_in();
        let challenge = send(&codes, &ada()).await;

        let verdict = db::transaction(async |_| codes.verify_code(&ada(), &sign_in, "not it").await).await?;
        assert_eq!(verdict, rejected(Rejection::Wrong));
        assert_eq!(attempts_counted().await?, Some(1));

        let verdict =
            db::transaction(async |_| codes.verify_code(&ada(), &sign_in, challenge.code.expose()).await).await?;
        assert!(verdict.is_accepted());

        Ok(())
    })
    .await
}

/// A link is redeemed in a transaction of the crate's own too, so that a link that was accepted
/// stays used whatever the caller does next. Inside a transaction of the caller's it isn't looked
/// at, whether it is the link that was sent, another one, or not shaped like one.
#[laravel::test]
async fn a_link_is_not_redeemed_inside_the_callers_transaction() {
    let app = configure().with_env("EMAIL_CODE_LINKS", "true").create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let sign_in = Purpose::sign_in();
        let challenge = send(&codes, &ada()).await;
        let link = challenge.link.expect("links are on");

        for token in [link.expose(), &"a".repeat(43), "short"] {
            assert_eq!(
                common::post_link_in_transaction(&app, &codes, &sign_in, token).await,
                "not-checked",
                "{}",
                token.len()
            );
        }

        assert_eq!(
            common::post_link(&app, &codes, &sign_in, link.expose()).await,
            Some((ada(), sign_in))
        );
    })
    .await;
}

#[laravel::test]
async fn an_application_can_let_links_join_its_transactions() {
    let app = configure()
        .with_envs([("EMAIL_CODE_LINKS", "true"), ("EMAIL_CODE_JOIN_TRANSACTIONS", "true")])
        .create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let sign_in = Purpose::sign_in();
        let challenge = send(&codes, &ada()).await;
        let link = challenge.link.expect("links are on");

        assert_eq!(
            common::post_link_in_transaction(&app, &codes, &sign_in, &"a".repeat(43)).await,
            "rejected Wrong"
        );
        assert_eq!(
            common::post_link_in_transaction(&app, &codes, &sign_in, link.expose()).await,
            "accepted ada@example.test sign-in"
        );
        assert_eq!(
            common::post_link_in_transaction(&app, &codes, &sign_in, link.expose()).await,
            "rejected Wrong"
        );
    })
    .await;
}

/// The refusal comes before anything else, so it is the same for an address that is out of
/// wrong codes for the day.
#[laravel::test]
async fn an_address_out_of_wrong_codes_is_not_checked_inside_a_transaction_either() -> laravel::Result<()> {
    let app = configure().with_env("EMAIL_CODE_WRONG_CODES_PER_DAY", "1").create();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;
        let sign_in = Purpose::sign_in();
        send(&codes, &ada()).await;
        assert_eq!(
            codes.verify_code(&ada(), &sign_in, "not it").await?,
            rejected(Rejection::Wrong)
        );
        assert_eq!(
            codes.verify_code(&ada(), &sign_in, "not it").await?,
            rejected(Rejection::LockedOut)
        );

        let checked = db::transaction(async |_| codes.verify_code(&ada(), &sign_in, "not it").await).await;
        assert!(checked.is_err(), "{checked:?}");

        Ok(())
    })
    .await
}
