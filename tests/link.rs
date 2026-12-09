//! A magic link through real requests: only a `POST` reaches `verify_link`.
//!
//! Runs on SQLite unless `DATABASE_URL` names another database, as CI does for PostgreSQL, MySQL
//! and MariaDB.

mod common;

use email_code_for_laravel::{Email, EmailCodes, Issue, LinkToken, Purpose, SubmittedLink};
use laravel::axum::http::Method;
use laravel::container::Inject;
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::testing::prelude::*;
use proptest::prelude::*;
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::{Config, TestRunner};

async fn redeem(codes: Inject<EmailCodes>, link: SubmittedLink) -> laravel::Result<&'static str> {
    Ok(if codes.verify_link(&link).await?.is_accepted() {
        "accepted"
    } else {
        "rejected"
    })
}

/// An application whose routes all hand the link to `verify_link`, including ones registered for
/// the wrong methods, as a mistaken application would.
fn configure() -> ApplicationBuilder {
    common::configure()
        .with_envs([
            ("EMAIL_CODE_LINKS", "true"),
            ("EMAIL_CODE_SEND_COOLDOWN", "0"),
            ("EMAIL_CODE_SENDS_PER_HOUR", "0"),
        ])
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.any("/login/link/{token}", redeem);
                route.post("/teams/{team}/link/{token}", redeem);
                route.post("/login/link", redeem);
            });
        })
}

async fn sent_link(app: &Application) -> LinkToken {
    let codes = app.resolve::<EmailCodes>().await;
    let email = Email::parse("ada@example.test").unwrap();

    match codes.issue(&email, &Purpose::sign_in()).await.unwrap() {
        Issue::Sent(challenge) => challenge.link.expect("links are on"),
        Issue::Throttled(wait) => panic!("throttled although the send limits are off: {wait:?}"),
    }
}

async fn open_links() -> i64 {
    db::query!("SELECT COUNT(*) FROM email_code_challenges WHERE link_hash IS NOT NULL")
        .scalar::<i64>()
        .await
        .unwrap()
        .unwrap()
}

fn methods() -> impl Strategy<Value = Vec<Method>> {
    let method = prop_oneof![
        3 => Just(Method::GET),
        2 => Just(Method::POST),
        1 => Just(Method::HEAD),
        1 => Just(Method::PUT),
        1 => Just(Method::PATCH),
        1 => Just(Method::DELETE),
        1 => Just(Method::OPTIONS),
    ];

    prop::collection::vec(method, 1..12)
}

/// Whatever requests arrive for a link's URL, in whatever order, the first `POST` redeems it and
/// nothing else does: every other method is refused with a `405` and leaves the link open.
#[laravel::test]
async fn only_the_first_post_redeems_a_link() {
    let app = configure().create();
    let mut runner = TestRunner::new(Config::default());
    let inputs = methods();

    app.scope(async || {
        for case in 0..40 {
            let requests = inputs.new_tree(&mut runner).unwrap().current();
            db::table("email_code_challenges").delete().await.unwrap();
            let link = sent_link(&app).await;
            let uri = format!("/login/link/{}", link.expose());
            let mut open = true;

            for (index, method) in requests.iter().enumerate() {
                let response = app.request(method.clone(), &uri).await;
                let at = format!("case {case}, request {index} of {requests:?}");

                if *method == Method::POST {
                    response.assert_ok();
                    assert_eq!(response.text(), if open { "accepted" } else { "rejected" }, "{at}");
                    open = false;
                } else {
                    assert_eq!(response.status().as_u16(), 405, "{at}");
                }

                assert_eq!(open_links().await, i64::from(open), "{at}");
            }
        }
    })
    .await;
}

#[laravel::test]
async fn the_token_is_found_among_other_route_parameters() {
    let app = configure().create();

    app.scope(async || {
        let link = sent_link(&app).await;
        let response = app.post(format!("/teams/7/link/{}", link.expose())).await;

        response.assert_ok();
        assert_eq!(response.text(), "accepted");
    })
    .await;
}

#[laravel::test]
async fn a_route_without_a_token_parameter_is_an_error_not_a_sign_in() {
    let app = configure().create();

    app.scope(async || {
        sent_link(&app).await;

        app.post("/login/link").await.assert_status(500);
        assert_eq!(open_links().await, 1);
    })
    .await;
}

#[laravel::test]
async fn a_malformed_token_is_rejected_like_a_wrong_one() {
    let app = configure().create();

    app.scope(async || {
        sent_link(&app).await;
        let response = app.post("/login/link/not-a-token").await;

        response.assert_ok();
        assert_eq!(response.text(), "rejected");
        assert_eq!(open_links().await, 1);
    })
    .await;
}
