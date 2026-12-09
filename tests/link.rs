//! A magic link through real requests: only the `POST` that `post_link` registers reaches
//! `verify_link`.
//!
//! Runs on SQLite unless `DATABASE_URL` names another database, as CI does for PostgreSQL, MySQL
//! and MariaDB.

mod common;

use email_code_for_laravel::{Email, EmailCodes, Issue, LinkRoutes, LinkToken, Purpose, SubmittedLink};
use laravel::axum::http::Method;
use laravel::container::Inject;
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;
use laravel::routing::Params;
use laravel::testing::prelude::*;
use proptest::prelude::*;
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::{Config, TestRunner};

async fn redeem(link: SubmittedLink, codes: Inject<EmailCodes>) -> laravel::Result<&'static str> {
    Ok(if codes.verify_link(&link, &Purpose::sign_in()).await?.is_accepted() {
        "accepted"
    } else {
        "rejected"
    })
}

/// A handler that takes nothing but the link.
async fn redeem_alone(link: SubmittedLink) -> laravel::Result<&'static str> {
    let codes = laravel::resolve::<EmailCodes>().await?;

    Ok(if codes.verify_link(&link, &Purpose::sign_in()).await?.is_accepted() {
        "accepted"
    } else {
        "rejected"
    })
}

/// A handler with more arguments, ending in one that reads the request's body.
async fn redeem_for_team(
    link: SubmittedLink,
    Params((team, _)): Params<(u32, String)>,
    codes: Inject<EmailCodes>,
    request: Request,
) -> laravel::Result<String> {
    let verdict = redeem(link, codes).await?;

    Ok(format!("{verdict} for team {team} by {}", request.method()))
}

fn with_links() -> ApplicationBuilder {
    common::configure().with_envs([
        ("EMAIL_CODE_LINKS", "true"),
        ("EMAIL_CODE_SEND_COOLDOWN", "0"),
        ("EMAIL_CODE_SENDS_PER_HOUR", "0"),
    ])
}

/// An application that redeems links the way the README shows: the emailed address answers a
/// `GET` with a page, and the page's button posts to the same address.
fn configure() -> ApplicationBuilder {
    with_links().with_routing(|routing, _| {
        routing.web(|route| {
            route.get("/login/link/{token}", async || "press the button");
            route.post_link("/login/link/{token}", redeem);
            route.post_link("/alone/{token}", redeem_alone);
            route.post_link("/teams/{team}/link/{token}", redeem_for_team);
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

/// Whatever requests arrive for a link's address, in whatever order, the first `POST` redeems it
/// and nothing else does: a `GET` gets the page, other methods are refused or answered by the
/// framework, and all of them leave the link open.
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
                    // The page, the framework's own answer to `OPTIONS`, or a refusal: never
                    // the handler's verdict.
                    let body = response.text();
                    assert!([200, 405].contains(&response.status().as_u16()), "{at}");
                    assert!(
                        ["press the button", ""].contains(&body.as_str()) || response.status() == 405,
                        "{at}: {body}"
                    );
                }

                assert_eq!(open_links().await, i64::from(open), "{at}");
            }
        }
    })
    .await;
}

#[laravel::test]
async fn a_link_handler_takes_the_same_arguments_as_any_handler() {
    let app = configure().create();

    app.scope(async || {
        let link = sent_link(&app).await;
        let response = app.post(format!("/teams/7/link/{}", link.expose())).await;
        response.assert_ok();
        assert_eq!(response.text(), "accepted for team 7 by POST");

        let link = sent_link(&app).await;
        let response = app.post(format!("/alone/{}", link.expose())).await;
        response.assert_ok();
        assert_eq!(response.text(), "accepted");
    })
    .await;
}

/// A link route that names no token is a mistake in the application, and it is found when the
/// application starts, before any request.
#[test]
#[should_panic(expected = "a link route needs a `{token}` parameter, and `/login/link` has none")]
fn a_link_route_without_a_token_parameter_stops_the_application_from_starting() {
    with_links()
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.post_link("/login/link", redeem);
            });
        })
        .create();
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
