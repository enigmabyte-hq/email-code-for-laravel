//! Model-based and property-based tests through the real database.
//!
//! Every test here runs on whichever database `DATABASE_URL` names, and CI runs the file once per
//! supported database, so a difference between them shows up as a disagreement with the model.

mod common;

use email_code_for_laravel::{
    Challenge, Email, EmailCodeConfig, EmailCodes, Issue, Purpose, Rejection, Verdict, VerifiedEmail,
};
use laravel::db::{self, values};
use laravel::foundation::ApplicationBuilder;
use proptest::prelude::*;
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::{Config, TestRunner};

laravel::db::migrations!(fn test_tables = "tests/migrations");

/// How many random cases each test plays. Raise it with `EMAIL_CODE_TEST_CASES` for a longer run.
fn cases() -> u32 {
    std::env::var("EMAIL_CODE_TEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(150)
}

fn runner() -> TestRunner {
    TestRunner::new(Config::default())
}

/// An application with the send limits off, for tests that send to one address many times.
fn unthrottled() -> ApplicationBuilder {
    common::configure().with_envs([("EMAIL_CODE_SEND_COOLDOWN", "0"), ("EMAIL_CODE_SENDS_PER_HOUR", "0")])
}

async fn sent(codes: &EmailCodes, email: &Email, purpose: &Purpose) -> Challenge {
    match codes.issue(email, purpose).await.unwrap() {
        Issue::Sent(challenge) => challenge,
        Issue::Throttled(wait) => panic!("throttled although the send limits are off: {wait:?}"),
    }
}

/// Random sequences of sends, guesses, link opens, waits and purges leave the service and the
/// reference model in agreement at every step.
#[laravel::test]
async fn the_service_agrees_with_the_model() {
    let mut runner = runner();
    let inputs = (common::settings(), common::steps());

    for case in 0..cases() {
        let (settings, steps) = inputs.new_tree(&mut runner).unwrap().current();
        // Settings belong to the application, so each case gets an application of its own.
        let registered = settings.registered.clone();
        let app = common::configure()
            .with_config(move |config, _| *config.section_mut::<EmailCodeConfig>() = registered.clone())
            .create();

        app.scope(async || {
            app.freeze_time();
            let codes = app.resolve::<EmailCodes>().await;
            assert_eq!(codes.config(), &settings.registered);

            if let Err(disagreement) = Box::pin(common::play(&app, &codes, &settings.in_force, &steps)).await {
                panic!("case {case}: {disagreement}\nsettings: {settings:#?}\nsteps: {steps:#?}");
            }
        })
        .await;
    }
}

/// Addresses a database may compare as equal: the same letters with and without accents, in
/// other scripts' look-alikes, or with trailing characters some collations ignore.
fn look_alike_addresses() -> impl Strategy<Value = (String, String)> {
    let variants = prop::sample::select(vec![
        ("jose", "josé"),
        ("strasse", "straße"),
        ("resume", "résumé"),
        ("istanbul", "ıstanbul"),
        ("alpha", "аlpha"),
        ("zoe", "zoë"),
        ("angstrom", "ångström"),
        ("abc", "ａｂｃ"),
        ("cafe", "cafe\u{301}"),
        ("user", "user\u{200b}"),
        ("o", "ø"),
        ("ae", "æ"),
    ]);

    (variants, "[a-z]{1,10}", any::<bool>()).prop_map(|((plain, marked), domain, in_domain)| {
        if in_domain {
            (format!("{domain}@{plain}.test"), format!("{domain}@{marked}.test"))
        } else {
            (format!("{plain}@{domain}.test"), format!("{marked}@{domain}.test"))
        }
    })
}

/// MySQL and MariaDB compare text without regard to accents or case by default, and PostgreSQL
/// and SQLite compare it exactly. A look-alike is refused (a local part outside ASCII), or is the
/// same address once its domain is written in ASCII, or else its challenges are kept apart from
/// the first address's: it can't redeem them, use up their attempts or replace them.
#[laravel::test]
async fn look_alike_addresses_never_share_a_challenge() {
    let app = unthrottled().create();
    let sign_in = Purpose::sign_in();
    let mut runner = runner();
    let inputs = look_alike_addresses();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;

        let mut distinct = 0;
        for _ in 0..cases() {
            let (first, second) = inputs.new_tree(&mut runner).unwrap().current();
            let first = Email::parse(&first).unwrap();
            let Ok(second) = Email::parse(&second) else {
                continue;
            };
            if first == second {
                assert!(second.as_str().is_ascii());
                continue;
            }
            distinct += 1;
            db::table("email_code_challenges").delete().await.unwrap();
            laravel::cache::flush().await.unwrap();

            let code = sent(&codes, &first, &sign_in).await.code;
            let code = code.expose();

            // The look-alike has no challenge of its own, so nothing it does is counted anywhere.
            for _ in 0..10 {
                let verdict = codes.verify_code(&second, &sign_in, code).await.unwrap();
                assert_eq!(
                    verdict,
                    Verdict::Rejected(Rejection::NoChallenge),
                    "{first} and {second}"
                );
            }

            // A challenge sent to the look-alike doesn't replace the first address's.
            let other = sent(&codes, &second, &sign_in).await.code;
            assert_eq!(
                codes.verify_code(&second, &sign_in, code).await.unwrap().is_accepted(),
                other.expose() == code,
                "{first} and {second}"
            );
            let verdict = codes.verify_code(&first, &sign_in, code).await.unwrap();
            assert_eq!(common::accepted(verdict), Some((first.clone(), sign_in)));
        }

        assert!(
            distinct > cases() / 10,
            "only {distinct} look-alike pairs were distinct addresses"
        );
    })
    .await;
}

/// The emails in the users table that a lookup by `email = ?` finds for this address.
async fn users_matching(email: &str) -> Vec<String> {
    let rows = db::query!("SELECT email FROM users WHERE email = {email}")
        .select()
        .await
        .unwrap();

    let mut found: Vec<String> = rows.iter().map(|row| row.try_get("email").unwrap()).collect();
    found.sort();
    found
}

/// Fills the users table with pairs of look-alike addresses as `Email::parse` writes them, in
/// any letter case, and checks that a lookup by `email = ?` for each finds its own row and no
/// other.
async fn each_parsed_address_finds_only_its_own_user() {
    let mut runner = runner();
    let inputs = (look_alike_addresses(), any::<bool>());

    let mut checked = 0;
    for _ in 0..cases() {
        let ((first, second), shout) = inputs.new_tree(&mut runner).unwrap().current();
        let second = if shout { second.to_uppercase() } else { second };
        let (Ok(first), Ok(second)) = (Email::parse(&first), Email::parse(&second)) else {
            continue;
        };
        db::table("users").delete().await.unwrap();
        db::table("users")
            .insert(values! { email: first.as_str() })
            .await
            .unwrap();
        if first != second {
            db::table("users")
                .insert(values! { email: second.as_str() })
                .await
                .unwrap();
        }

        for email in [&first, &second] {
            let found = users_matching(email.as_str()).await;
            assert_eq!(found, vec![email.as_str().to_owned()], "{first} and {second}");
            assert!(email.is_exactly(&found[0]));
            assert_eq!(email.as_str(), found[0]);
        }
        assert_eq!(first.is_exactly(second.as_str()), first == second);
        checked += 1;
    }

    assert!(checked > cases() / 4, "only {checked} pairs were checked");
}

/// An application finds the account for a verified address with `email = ?` on a users table
/// in the database's default collation. MySQL and MariaDB match look-alikes there by default,
/// which the first check shows; addresses from `Email::parse` each find only their own row.
#[laravel::test]
async fn parsed_addresses_find_only_their_own_user() {
    let app = common::configure().with_migrations(test_tables()).create();
    let database = std::env::var("DATABASE_URL").unwrap_or_default();
    let folds_accents = database.starts_with("mysql") || database.starts_with("mariadb");

    app.scope(async || {
        db::table("users")
            .insert(values! { email: "bob@gmaíl.com" })
            .await
            .unwrap();
        assert_eq!(
            users_matching("bob@gmail.com").await.len(),
            usize::from(folds_accents),
            "the users table's collation on {database:?} isn't the one this test expects"
        );
        // Whatever the collation lets the lookup find, the row is not this address's own.
        let typed = Email::parse("bob@gmail.com").unwrap();
        for found in users_matching(typed.as_str()).await {
            assert!(!typed.is_exactly(&found), "{found}");
            assert_ne!(typed.as_str(), found);
        }

        each_parsed_address_finds_only_its_own_user().await;
    })
    .await;
}

/// PostgreSQL compares text exactly by default, but a column can be given a collation that
/// ignores accents and case, and then it matches look-alikes as MySQL and MariaDB do by default.
/// The first check shows that on such a column. Addresses from `Email::parse` each find only
/// their own row there too. The other databases have no such collation to set up, so the test
/// has nothing to check on them.
#[laravel::test]
async fn parsed_addresses_find_only_their_own_user_under_an_accent_blind_postgres_collation() {
    let database = std::env::var("DATABASE_URL").unwrap_or_default();
    if !database.starts_with("postgres") {
        return;
    }
    let app = common::configure().with_migrations(test_tables()).create();

    app.scope(async || {
        db::query!(
            "CREATE COLLATION IF NOT EXISTS email_code_accent_blind
                (provider = icu, locale = 'und-u-ks-level1', deterministic = false)"
        )
        .unprepared()
        .await
        .unwrap();
        db::query!("ALTER TABLE users ALTER COLUMN email TYPE varchar(254) COLLATE email_code_accent_blind")
            .unprepared()
            .await
            .unwrap();

        db::table("users")
            .insert(values! { email: "bob@exámple.com" })
            .await
            .unwrap();
        assert_eq!(
            users_matching("bob@example.com").await,
            vec!["bob@exámple.com".to_owned()],
            "the collation doesn't ignore accents, so this test would show nothing"
        );
        assert_eq!(users_matching("BOB@EXAMPLE.COM").await.len(), 1);

        each_parsed_address_finds_only_its_own_user().await;
    })
    .await;
}

/// SQLite compares text exactly by default. The loosest collation it has built in is `NOCASE`,
/// which ignores the case of ASCII letters and nothing else, so an accented look-alike stays a
/// different address even there. Addresses from `Email::parse` each find only their own row.
#[laravel::test]
async fn parsed_addresses_find_only_their_own_user_under_sqlites_loosest_collation() {
    if std::env::var("DATABASE_URL").is_ok_and(|database| !database.starts_with("sqlite")) {
        return;
    }
    let app = common::configure().with_migrations(test_tables()).create();

    app.scope(async || {
        db::query!("DROP TABLE users").unprepared().await.unwrap();
        db::query!("CREATE TABLE users (id integer primary key, email varchar(254) COLLATE NOCASE)")
            .unprepared()
            .await
            .unwrap();

        db::table("users")
            .insert(values! { email: "bob@exámple.com" })
            .await
            .unwrap();
        assert_eq!(users_matching("bob@example.com").await.len(), 0);
        assert_eq!(users_matching("BOB@EXÁMPLE.COM").await.len(), 0);
        assert_eq!(
            users_matching("BOB@exámple.COM").await.len(),
            1,
            "the column doesn't ignore ASCII case, so this test would show nothing"
        );

        each_parsed_address_finds_only_its_own_user().await;
    })
    .await;
}

/// A verified address reads as the address it was checked for, however it is asked.
fn verified_is(verified: &VerifiedEmail, email: &Email) {
    assert_eq!(verified, email);
    assert_eq!(email, verified);
    assert_eq!(verified.email(), email);
    assert_eq!(verified.as_str(), email.as_str());
    assert_eq!(verified.to_string(), email.to_string());
    assert_eq!(verified.clone().into_email(), *email);
}

/// Two purposes a database might compare as equal: the same name with its hyphens and
/// underscores swapped, removed or doubled, or with a character more.
fn similar_purposes() -> impl Strategy<Value = (String, String)> {
    ("[a-z0-9]{1,8}([_-][a-z0-9]{1,8}){1,3}", 0_usize..5).prop_map(|(name, change)| {
        let similar = match change {
            0 => name.replace('-', "_"),
            1 => name.replace('_', "-"),
            2 => name.replace(['-', '_'], ""),
            3 => name.replace('-', "--").replace('_', "__"),
            _ => format!("{name}-"),
        };

        (name, similar)
    })
}

/// A link sent for one purpose is neither shown nor redeemed for a purpose with a similar name,
/// on any database, and stays good for its own.
#[laravel::test]
async fn a_link_is_never_good_for_a_similarly_named_purpose() {
    let app = unthrottled().with_env("EMAIL_CODE_LINKS", "true").create();
    let mut runner = runner();
    let inputs = similar_purposes();
    let email = Email::parse("ada@example.test").unwrap();

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;

        let mut distinct = 0;
        for _ in 0..cases() {
            let (name, similar) = inputs.new_tree(&mut runner).unwrap().current();
            if name == similar {
                continue;
            }
            distinct += 1;
            let (purpose, similar) = (common::purpose_named(&name), common::purpose_named(&similar));

            let link = sent(&codes, &email, &purpose).await.link.expect("links are on");
            // The similar purpose has an open link of its own, which must not be mistaken either.
            let other = sent(&codes, &email, &similar).await.link.expect("links are on");

            for (link, wrong, right) in [(&link, similar, purpose), (&other, purpose, similar)] {
                assert_eq!(codes.link_email(link.expose(), &wrong).await.unwrap(), None);
                assert_eq!(common::post_link(&app, &codes, &wrong, link.expose()).await, None);
                assert_eq!(
                    codes.link_email(link.expose(), &right).await.unwrap(),
                    Some(email.clone())
                );
                assert_eq!(
                    common::post_link(&app, &codes, &right, link.expose()).await,
                    Some((email.clone(), right))
                );
            }
        }

        assert!(distinct > cases() / 2, "only {distinct} pairs of purposes differed");
    })
    .await;
}

/// What goes into the table comes back unchanged on every database: addresses of any length with
/// domains in any script, and expiry times anywhere a clock could be.
#[laravel::test]
async fn links_return_the_exact_address_and_purpose_on_every_database() {
    let app = unthrottled().with_env("EMAIL_CODE_LINKS", "true").create();
    let mut runner = runner();
    let inputs = (
        "[a-zA-Z0-9!#$%&'*+/=?^_`{|}~-]{1,30}(\\.[a-zA-Z0-9!#$%&'*+/=?^_`{|}~-]{1,30})?",
        "[a-zà-öø-ÿа-яα-ω一-龥0-9]{1,30}(\\.[a-zà-öø-ÿа-яα-ω一-龥0-9]{1,30}){0,3}",
        "[a-z0-9_-]{1,64}",
        0_i64..=4_000_000_000,
    );

    app.scope(async || {
        let codes = app.resolve::<EmailCodes>().await;

        let mut parsed = 0;
        let mut previous: Option<Email> = None;
        for _ in 0..cases() {
            let (local, domain, purpose, at) = inputs.new_tree(&mut runner).unwrap().current();
            let Ok(email) = Email::parse(&format!("{local}@{domain}")) else {
                continue;
            };
            parsed += 1;
            let purpose = common::purpose_named(&purpose);
            app.travel_to(laravel::time::Timestamp::from_second(at).unwrap());

            let challenge = sent(&codes, &email, &purpose).await;
            assert_eq!(challenge.expires_at.as_second(), at + 900);

            let link = challenge.link.expect("links are on");
            let Some((by_link, for_purpose)) = common::post_link(&app, &codes, &purpose, link.expose()).await else {
                panic!("the link for {email} was rejected")
            };
            assert_eq!(for_purpose, purpose);
            assert_eq!(by_link, email);

            // The code of a second challenge proves the same address.
            let code = sent(&codes, &email, &purpose).await.code;
            let verdict = codes.verify_code(&email, &purpose, code.expose()).await.unwrap();
            let Verdict::Accepted { email: by_code, .. } = verdict else {
                panic!("the code for {email} was rejected: {verdict:?}")
            };
            verified_is(&by_code, &email);
            assert_eq!(by_code, by_link);
            if let Some(other) = previous.replace(email.clone()).filter(|other| *other != email) {
                assert_ne!(by_code, other);
                assert_ne!(other, by_code);
            }
        }

        assert!(parsed > cases() / 2, "only {parsed} addresses parsed");
    })
    .await;
}
