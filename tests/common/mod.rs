//! The test application, and a reference model of the challenge lifecycle with a runner that plays
//! the same random steps against the model and the real service and fails on the first step
//! where they disagree.
//!
//! The model is written for clarity, not speed, and shares no logic with the crate: it restates
//! the rules from the README in the plainest way it can.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use email_code_for_laravel::{
    CodeRules, Email, EmailCodeConfig, EmailCodeServiceProvider, EmailCodes, Issue, Limits, LinkRoutes, Purpose,
    Rejection, SubmittedLink, Verdict,
};
use laravel::axum::http::Method;
use laravel::container::Inject;
use laravel::db;
use laravel::foundation::ApplicationBuilder;
use laravel::routing::Params;
use laravel::testing::prelude::*;
use proptest::prelude::*;

/// The application under test. `DATABASE_URL` names its database, which is how CI runs the same
/// tests on PostgreSQL, MySQL and MariaDB. The rest of this applies only when it isn't set, and
/// the tests run on SQLite.
///
/// On SQLite each application gets a file of its own, named after the test's thread and how many
/// applications the test has built. SQLite allows one writer per file, and tests that build many
/// applications would otherwise make the tests beside them wait on its lock until they time out.
/// A test that builds one application after another can't share a file between them either: an
/// application's connection closes on a thread of its own, some time after the application is
/// dropped, and until then it holds the file's write lock.
pub fn configure() -> ApplicationBuilder {
    thread_local! {
        static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }
    let built = BUILT.replace(BUILT.get() + 1);
    let thread = std::thread::current();
    let test: String = thread
        .name()
        .unwrap_or("main")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let sqlite = format!(
        "sqlite://{}/target/tests-{test}-{built}.sqlite?mode=rwc",
        env!("CARGO_MANIFEST_DIR")
    );
    let database = std::env::var("DATABASE_URL").unwrap_or(sqlite);

    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_env("DATABASE_URL", database)
        .with_providers(|providers| {
            providers.add(EmailCodeServiceProvider);
        })
        .with_services(|app| {
            app.singleton(async |_| Ok(Playing::default()));
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                // As an application would: the emailed link opens a page that redeems nothing and
                // names the address, and the page's button posts to the same address.
                route.get(LINK_ROUTE, show_link);
                route.post_link(LINK_ROUTE, redeem_link);
                route.post_link(LINK_IN_TRANSACTION_ROUTE, redeem_link_in_transaction);
            });
        })
        .refresh_database()
}

const LINK_ROUTE: &str = "/model/link/{purpose}/{token}";
const LINK_IN_TRANSACTION_ROUTE: &str = "/model/link-in-transaction/{purpose}/{token}";
const CONFIRM_PAGE: &str = "confirm";
const NOT_CHECKED: &str = "not-checked";

/// The service under the settings the model is playing, for the link route to redeem with.
#[derive(Default)]
pub struct Playing(Mutex<Option<EmailCodes>>);

/// The page the emailed link opens: the word `confirm`, then the address the link was sent to
/// when it is still open.
async fn show_link(
    Params(mut parameters): Params<BTreeMap<String, String>>,
    playing: Inject<Playing>,
) -> laravel::Result<String> {
    let codes = playing.0.lock().unwrap().clone().expect("a model is playing");
    let token = parameters.remove("token").unwrap_or_default();
    let purpose = purpose_named(&parameters.remove("purpose").unwrap_or_default());

    Ok(match codes.link_email(&token, &purpose).await? {
        Some(email) => format!("{CONFIRM_PAGE} {}", email.as_str()),
        None => CONFIRM_PAGE.to_owned(),
    })
}

/// Redeems a link as an application's handler would, and answers with the verdict as text.
async fn redeem_link(
    link: SubmittedLink,
    Params(mut parameters): Params<BTreeMap<String, String>>,
    playing: Inject<Playing>,
) -> laravel::Result<String> {
    let codes = playing.0.lock().unwrap().clone().expect("a model is playing");
    let purpose = purpose_named(&parameters.remove("purpose").unwrap_or_default());

    Ok(match codes.verify_link(&link, &purpose).await? {
        Verdict::Accepted { email, purpose } => format!("accepted {} {}", email.as_str(), purpose.as_str()),
        Verdict::Rejected(reason) => format!("rejected {reason:?}"),
    })
}

/// Redeems a link inside a database transaction the handler opened and then commits. Answers
/// `not-checked` when the service refuses to look at the link there.
async fn redeem_link_in_transaction(
    link: SubmittedLink,
    Params(mut parameters): Params<BTreeMap<String, String>>,
    playing: Inject<Playing>,
) -> laravel::Result<String> {
    let codes = playing.0.lock().unwrap().clone().expect("a model is playing");
    let purpose = purpose_named(&parameters.remove("purpose").unwrap_or_default());

    match Box::pin(db::transaction(async |_| codes.verify_link(&link, &purpose).await)).await {
        Ok(Verdict::Accepted { email, purpose }) => Ok(format!("accepted {} {}", email.as_str(), purpose.as_str())),
        Ok(Verdict::Rejected(reason)) => Ok(format!("rejected {reason:?}")),
        Err(error) if error.to_string().contains("EMAIL_CODE_JOIN_TRANSACTIONS") => Ok(NOT_CHECKED.to_owned()),
        Err(error) => Err(error),
    }
}

/// Posts a link to the route that redeems it inside a transaction of the handler's own, under
/// `codes`' settings, and returns what the route answered: `accepted` with the address and
/// purpose, `rejected Wrong`, or `not-checked`.
pub async fn post_link_in_transaction(app: &Application, codes: &EmailCodes, purpose: &Purpose, token: &str) -> String {
    *app.resolve::<Playing>().await.0.lock().unwrap() = Some(codes.clone());
    let uri = LINK_IN_TRANSACTION_ROUTE
        .replace("{purpose}", purpose.as_str())
        .replace("{token}", token);

    app.post(uri).await.text()
}

/// The purpose a test's URL or generated case names. An application's purposes are fixed in its
/// source; a test that draws names at random keeps each one for the rest of the run.
pub fn purpose_named(name: &str) -> Purpose {
    Purpose::from_static(Box::leak(name.to_owned().into_boxed_str()))
}

/// Redeems a link the only way an application can: a `POST` to a route registered with
/// `post_link`, here the model's, under `codes`' settings. Returns the address and purpose the
/// route accepted, or `None` when it rejected the link.
pub async fn post_link(
    app: &Application,
    codes: &EmailCodes,
    purpose: &Purpose,
    token: &str,
) -> Option<(Email, Purpose)> {
    *app.resolve::<Playing>().await.0.lock().unwrap() = Some(codes.clone());
    let uri = LINK_ROUTE
        .replace("{purpose}", purpose.as_str())
        .replace("{token}", token);
    let response = app.post(uri).await;
    let (status, body) = (response.status().as_u16(), response.text());

    match body.split(' ').collect::<Vec<_>>().as_slice() {
        ["accepted", email, purpose] if status == 200 => Some((Email::parse(email).unwrap(), purpose_named(purpose))),
        ["rejected", "Wrong"] if status == 200 => None,
        _ => panic!("the link route answered {status}: {body}"),
    }
}

/// The methods a link's URL might be asked for with, other than the one that may redeem it.
const OTHER_METHODS: [Method; 6] = [
    Method::GET,
    Method::HEAD,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
];

pub fn create() -> Application {
    configure().create()
}

pub fn seconds_now() -> i64 {
    laravel::now().timestamp().as_second()
}

const EMAILS: [&str; 2] = ["ada@example.test", "grace@example.test"];
const PURPOSES: [&str; 2] = ["sign-in", "delete-account"];
/// The same purposes as constants. The model's steps use these, and the link route reads its
/// purpose's name from the URL when the request comes in.
const FIXED_PURPOSES: [Purpose; 2] = [Purpose::sign_in(), Purpose::from_static(PURPOSES[1])];

/// An address and purpose, as indexes into the lists above.
type Slot = (usize, usize);

#[derive(Clone, Debug)]
pub enum Step {
    Issue(Slot),
    /// Ask for an email at the same moment as the one before it: the new challenge is saved
    /// without closing the earlier one's link.
    RacingIssue(Slot),
    /// Type the code from the newest email.
    RightCode(Slot),
    /// Type a code that differs from the newest email's in one character.
    WrongCode(Slot),
    /// Type something that isn't shaped like a code.
    Gibberish(Slot),
    /// Type the newest code, or one a character off, inside a database transaction that the
    /// caller opened and then commits.
    CodeInTransaction {
        slot: Slot,
        right: bool,
    },
    /// Type the code from an earlier email.
    OlderCode(Slot),
    /// Type the newest code sent to `from`, as if it were for `at`.
    SomeoneElsesCode {
        at: Slot,
        from: Slot,
    },
    /// Open the newest email's link.
    RightLink(Slot),
    /// Open the newest email's link, or one that was never issued, on a route whose handler
    /// redeems it inside a database transaction that it opened and then commits.
    LinkInTransaction {
        slot: Slot,
        right: bool,
    },
    /// Open the link from an earlier email.
    OlderLink(Slot),
    /// Open a link that was never issued.
    UnknownLink,
    /// Open the newest email's link on the route for the other purpose.
    LinkForOtherPurpose(Slot),
    /// Load the page the newest email's link opens, which names the address without using the
    /// link up. `older` picks the link from an earlier email, and `elsewhere` loads it on the
    /// route for the other purpose.
    ShowLink {
        slot: Slot,
        older: bool,
        elsewhere: bool,
    },
    /// Ask for the newest email's link with a method other than `POST`, as a mail scanner, a
    /// link preview or a mistaken client would. The second number picks the method.
    LinkByOtherMethod(Slot, usize),
    Wait(i64),
    Purge,
}

fn slot() -> impl Strategy<Value = Slot> {
    (0..EMAILS.len(), 0..PURPOSES.len())
}

pub fn steps() -> impl Strategy<Value = Vec<Step>> {
    let step = prop_oneof![
        4 => slot().prop_map(Step::Issue),
        2 => slot().prop_map(Step::RacingIssue),
        3 => slot().prop_map(Step::RightCode),
        4 => slot().prop_map(Step::WrongCode),
        1 => slot().prop_map(Step::Gibberish),
        2 => (slot(), any::<bool>()).prop_map(|(slot, right)| Step::CodeInTransaction { slot, right }),
        1 => slot().prop_map(Step::OlderCode),
        1 => (slot(), slot()).prop_map(|(at, from)| Step::SomeoneElsesCode { at, from }),
        2 => slot().prop_map(Step::RightLink),
        2 => (slot(), any::<bool>()).prop_map(|(slot, right)| Step::LinkInTransaction { slot, right }),
        1 => slot().prop_map(Step::OlderLink),
        1 => Just(Step::UnknownLink),
        2 => (slot(), any::<bool>(), any::<bool>()).prop_map(|(slot, older, elsewhere)| Step::ShowLink { slot, older, elsewhere }),
        1 => slot().prop_map(Step::LinkForOtherPurpose),
        3 => (slot(), 0..OTHER_METHODS.len()).prop_map(|(slot, method)| Step::LinkByOtherMethod(slot, method)),
        4 => (1_i64..=400).prop_map(Step::Wait),
        1 => Just(Step::Purge),
    ];

    prop::collection::vec(step, 1..60)
}

/// The settings a case is played under: what the application registers, and what that puts in
/// force for each of the two purposes. The model reads the second, which is put together here
/// field by field, not by the crate.
#[derive(Clone, Debug)]
pub struct Settings {
    pub registered: EmailCodeConfig,
    pub in_force: [EmailCodeConfig; 2],
}

/// What one purpose's settings are made from: attempts, time to live, links, each secret once,
/// and wrong codes per day.
type Dials = (u32, u32, bool, bool, u32);

fn dials() -> impl Strategy<Value = Dials> {
    let wrong_codes_per_day = prop_oneof![1 => Just(0_u32), 4 => 2_u32..=12];

    (
        2_u32..=4,
        60_u32..=600,
        any::<bool>(),
        any::<bool>(),
        wrong_codes_per_day,
    )
}

fn limits((_, ttl, _, _, wrong_codes_per_day): Dials) -> Limits {
    Limits {
        ttl,
        send_cooldown: 0,
        sends_per_hour: if wrong_codes_per_day == 0 { 1_000 } else { 0 },
        wrong_codes_per_day,
    }
    .checked()
}

/// Characters in a code. With the daily wrong-code cap off, the send limit that no case reaches
/// allows so many wrong codes a day that six characters would be refused.
fn code_length((.., wrong_codes_per_day): Dials) -> usize {
    if wrong_codes_per_day == 0 { 8 } else { 6 }
}

/// Settings to play under. The send limits are out of reach: they belong to the framework's rate
/// limiter, and `tests/package.rs` checks that they are applied. The daily wrong-code cap is
/// usually on and low, so the steps run into it, and the model restates how the rate limiter
/// spends and returns it. Sometimes it is off, with an hourly send limit no case reaches, since
/// one of the two must be on. Code and link checks may or may not join a transaction the caller
/// opened.
/// Half the time the second purpose has settings of its own.
pub fn settings() -> impl Strategy<Value = Settings> {
    (dials(), prop::option::of(dials()), any::<bool>()).prop_map(|(application, second_purpose, join_transactions)| {
        let in_force = |dials: Dials| {
            let (max_attempts, _, links, each_secret_once, _) = dials;
            let mut config = EmailCodeConfig::default();
            config.code_length = code_length(dials);
            email_code_for_laravel::DEFAULT_ALPHABET.clone_into(&mut config.alphabet);
            config.max_attempts = max_attempts;
            config.links = links;
            config.each_secret_once = each_secret_once;
            config.transaction_attempts = 5;
            config.join_transactions = join_transactions;
            config.prune = true;

            config.with_limits(limits(dials))
        };

        let mut registered = in_force(application);
        if let Some(dials) = second_purpose {
            let (max_attempts, _, links, each_secret_once, _) = dials;
            let own = registered.purpose(FIXED_PURPOSES[1]);
            own.rules = Some(CodeRules {
                alphabet: email_code_for_laravel::DEFAULT_ALPHABET,
                code_length: code_length(dials),
                max_attempts,
            });
            own.limits = Some(limits(dials));
            own.links = Some(links);
            own.each_secret_once = Some(each_secret_once);
        }

        Settings {
            registered,
            in_force: [in_force(application), in_force(second_purpose.unwrap_or(application))],
        }
    })
}

/// What a step did, in terms the model and the service can be compared on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    Sent,
    Throttled,
    Accepted(Slot),
    Rejected(Rejection),
    Purged(u64),
    Waited,
    /// The request never reached the code that redeems links: it was turned away, or it got
    /// the page with the button.
    Refused,
    /// The page with the button, naming the address of this slot when the link was open.
    Showed(Option<usize>),
    /// The code or link was not looked at, and the caller got an error.
    NotChecked,
}

/// The newest challenge for a slot, as the model understands it.
#[derive(Debug)]
struct Newest {
    code: String,
    link: Option<String>,
    expires_at: i64,
    attempts: u32,
    /// Wrong codes allowed, from the settings in force for its purpose.
    max_attempts: u32,
    code_open: bool,
    link_open: bool,
}

#[derive(Debug, Default)]
struct Inbox {
    /// When each challenge still in the table expires, the newest last.
    expiries: Vec<i64>,
    newest: Option<Newest>,
    older_codes: Vec<String>,
    older_links: Vec<String>,
}

#[derive(Debug)]
struct Model {
    /// The settings in force for each purpose.
    settings: [EmailCodeConfig; 2],
    inboxes: BTreeMap<Slot, Inbox>,
    /// For each address and purpose with wrong codes against it, the nanosecond at which its
    /// daily allowance is whole again.
    whole_again_at: BTreeMap<Slot, i128>,
}

const DAY_IN_NANOSECONDS: i128 = 86_400 * 1_000_000_000;

impl Model {
    /// How long one wrong code takes to come back: the day split evenly over the allowance.
    fn one_wrong_code(&self, slot: Slot) -> i128 {
        (DAY_IN_NANOSECONDS / i128::from(self.settings[slot.1].wrong_codes_per_day)).max(1)
    }

    /// Whether the address may have one more wrong code: counting it must not push the moment
    /// its allowance is whole again more than a day ahead.
    fn may_guess(&self, slot: Slot, now: i128) -> bool {
        if self.settings[slot.1].wrong_codes_per_day == 0 {
            return true;
        }
        let whole_again_at = self.whole_again_at.get(&slot).copied().unwrap_or(0).max(now);

        whole_again_at + self.one_wrong_code(slot) <= now + DAY_IN_NANOSECONDS
    }

    fn count_wrong_code(&mut self, slot: Slot, now: i128) {
        if self.settings[slot.1].wrong_codes_per_day == 0 {
            return;
        }
        let one = self.one_wrong_code(slot);
        let whole_again_at = self.whole_again_at.entry(slot).or_insert(0);
        *whole_again_at = (*whole_again_at).max(now) + one;
    }

    fn sent(&mut self, slot: Slot, now: i64, code: String, link: Option<String>) {
        let expires_at = now + i64::from(self.settings[slot.1].ttl);
        let max_attempts = self.settings[slot.1].max_attempts;
        let inbox = self.inboxes.entry(slot).or_default();

        if let Some(replaced) = inbox.newest.take() {
            inbox.older_codes.push(replaced.code);
            inbox.older_links.extend(replaced.link);
        }
        inbox.expiries.push(expires_at);
        inbox.newest = Some(Newest {
            code,
            link,
            expires_at,
            attempts: 0,
            max_attempts,
            code_open: true,
            link_open: true,
        });
    }

    /// Types a code. An address out of wrong codes is refused before anything is looked at; a
    /// wrong code counts against it, and a right one gives it its whole allowance back.
    fn type_code(&mut self, slot: Slot, now: i64, now_exactly: i128, typed: &str) -> Outcome {
        if !self.may_guess(slot, now_exactly) {
            return Outcome::Rejected(Rejection::LockedOut);
        }

        let outcome = self.check_code(slot, now, typed);
        match outcome {
            Outcome::Rejected(Rejection::Wrong) => self.count_wrong_code(slot, now_exactly),
            Outcome::Accepted(_) => {
                self.whole_again_at.remove(&slot);
            }
            _ => {}
        }

        outcome
    }

    fn check_code(&mut self, slot: Slot, now: i64, typed: &str) -> Outcome {
        let once = !self.settings[slot.1].each_secret_once;
        let Some(newest) = self.inboxes.get_mut(&slot).and_then(|inbox| inbox.newest.as_mut()) else {
            return Outcome::Rejected(Rejection::NoChallenge);
        };
        let max = newest.max_attempts;

        if newest.attempts >= max {
            return Outcome::Rejected(Rejection::LockedOut);
        }
        if !newest.code_open {
            return Outcome::Rejected(Rejection::AlreadyUsed);
        }
        if newest.expires_at <= now {
            return Outcome::Rejected(Rejection::Expired);
        }

        newest.attempts += 1;

        if typed.eq_ignore_ascii_case(&newest.code) {
            newest.code_open = false;
            newest.link_open &= !once;
            return Outcome::Accepted(slot);
        }
        if newest.attempts >= max {
            newest.code_open = false;
            newest.link_open = false;
        }

        Outcome::Rejected(Rejection::Wrong)
    }

    /// Opens a link on the route for `purpose`. A link only works on its own purpose's route.
    fn open_link(&mut self, now: i64, link: &str, purpose: usize) -> Outcome {
        let once = !self.settings[purpose].each_secret_once;

        for (&slot, inbox) in &mut self.inboxes {
            let Some(newest) = inbox.newest.as_mut() else { continue };
            if slot.1 == purpose && newest.link.as_deref() == Some(link) && newest.link_open && newest.expires_at > now
            {
                newest.link_open = false;
                newest.code_open &= !once;
                return Outcome::Accepted(slot);
            }
        }

        Outcome::Rejected(Rejection::Wrong)
    }

    /// The address an open link was sent to. Nothing changes.
    fn show_link(&self, now: i64, link: &str, purpose: usize) -> Outcome {
        let open = self.inboxes.iter().find(|(slot, inbox)| {
            slot.1 == purpose
                && inbox.newest.as_ref().is_some_and(|newest| {
                    newest.link.as_deref() == Some(link) && newest.link_open && newest.expires_at > now
                })
        });

        Outcome::Showed(open.map(|(slot, _)| slot.0))
    }

    fn purge(&mut self, now: i64) -> Outcome {
        let mut purged = 0;

        for inbox in self.inboxes.values_mut() {
            let held = inbox.expiries.len();
            inbox.expiries.retain(|&expires_at| expires_at > now);
            purged += (held - inbox.expiries.len()) as u64;
            if inbox.newest.as_ref().is_some_and(|newest| newest.expires_at <= now) {
                inbox.newest = None;
            }
        }

        Outcome::Purged(purged)
    }

    fn newest_code(&self, slot: Slot) -> Option<String> {
        self.inboxes
            .get(&slot)?
            .newest
            .as_ref()
            .map(|newest| newest.code.clone())
    }
}

fn address(slot: Slot) -> (Email, Purpose) {
    (Email::parse(EMAILS[slot.0]).unwrap(), FIXED_PURPOSES[slot.1])
}

/// The newest challenge for an address and purpose that still has an open link: its id and the
/// link's stored hash.
async fn newest_link_hash(email: &Email, purpose: &Purpose) -> laravel::Result<Option<(i64, String)>> {
    let newest = db::table("email_code_challenges")
        .filter(db::col("email").eq(email.as_str()) & db::col("purpose").eq(purpose.as_str()))
        .order_by(db::col("id").desc());
    let id: Option<i64> = newest.clone().value("id").await?;
    let link_hash: Option<String> = newest.value("link_hash").await?.flatten();

    Ok(id.zip(link_hash))
}

/// A code one character away from `code`, or a fixed code when there is none to be near.
fn near_miss(code: Option<&str>, settings: &EmailCodeConfig) -> String {
    let Some(code) = code else { return "AAAAAA".to_owned() };
    let alphabet = settings.alphabet.as_bytes();
    let mut typed = code.as_bytes().to_vec();
    let at = alphabet.iter().position(|&c| c == typed[0]).unwrap();
    typed[0] = alphabet[(at + 1) % alphabet.len()];

    String::from_utf8(typed).unwrap()
}

/// What the link route answered, read back into an outcome.
fn answered(status: u16, body: &str) -> Result<Outcome, String> {
    let words: Vec<&str> = body.split(' ').collect();

    match (status, words.as_slice()) {
        (405, _) | (200, [CONFIRM_PAGE | ""] | [CONFIRM_PAGE, _]) => Ok(Outcome::Refused),
        (200, ["accepted", email, purpose]) => Ok(Outcome::Accepted((
            EMAILS.iter().position(|known| known == email).unwrap(),
            PURPOSES.iter().position(|known| known == purpose).unwrap(),
        ))),
        (200, ["rejected", "Wrong"]) => Ok(Outcome::Rejected(Rejection::Wrong)),
        (200, [NOT_CHECKED]) => Ok(Outcome::NotChecked),
        _ => Err(format!("the link route answered {status}: {body}")),
    }
}

/// The address and purpose a verdict accepted, or `None` for a rejection. A test can't build an
/// accepted verdict to compare with, because only the crate makes a `VerifiedEmail`.
pub fn accepted(verdict: Verdict) -> Option<(Email, Purpose)> {
    match verdict {
        Verdict::Accepted { email, purpose } => Some((email.into_email(), purpose)),
        Verdict::Rejected(_) => None,
    }
}

fn verdict(verdict: Verdict) -> Outcome {
    match verdict {
        Verdict::Accepted { email, purpose } => Outcome::Accepted((
            EMAILS.iter().position(|known| *known == email.as_str()).unwrap(),
            PURPOSES.iter().position(|known| *known == purpose.as_str()).unwrap(),
        )),
        Verdict::Rejected(reason) => Outcome::Rejected(reason),
    }
}

/// Plays `steps` against the service and the model, starting from an empty table. Call it inside
/// the application, with its clock frozen.
#[allow(clippy::too_many_lines)]
pub async fn play(
    app: &Application,
    codes: &EmailCodes,
    in_force: &[EmailCodeConfig; 2],
    steps: &[Step],
) -> Result<(), String> {
    let mut model = Model {
        settings: in_force.clone(),
        inboxes: BTreeMap::new(),
        whole_again_at: BTreeMap::new(),
    };
    let failed = |error: laravel::Error| format!("the service failed: {error:?}");
    let start = seconds_now();
    *app.resolve::<Playing>().await.0.lock().unwrap() = Some(codes.clone());
    for (index, step) in steps.iter().enumerate() {
        let now = seconds_now();
        let now_exactly = laravel::now().timestamp().as_nanosecond();
        let typed_code = async |model: &mut Model, slot: Slot, typed: String| {
            let (email, purpose) = address(slot);
            let actual = verdict(codes.verify_code(&email, &purpose, &typed).await.map_err(failed)?);

            Ok::<_, String>((model.type_code(slot, now, now_exactly, &typed), actual))
        };
        let link_uri = |purpose: usize, token: &str| {
            LINK_ROUTE
                .replace("{purpose}", PURPOSES[purpose])
                .replace("{token}", token)
        };
        let requested = async |method: Method, purpose: usize, token: &str| {
            let response = app.request(method, link_uri(purpose, token)).await;

            answered(response.status().as_u16(), &response.text())
        };
        let opened_link = async |model: &mut Model, purpose: usize, token: String| {
            let actual = requested(Method::POST, purpose, &token).await?;

            Ok::<_, String>((model.open_link(now, &token, purpose), actual))
        };

        let (expected, actual) = match step {
            Step::Issue(slot) | Step::RacingIssue(slot) => {
                let settings = &in_force[slot.1];
                let (email, purpose) = address(*slot);
                let earlier = match step {
                    Step::RacingIssue(_) => newest_link_hash(&email, &purpose).await.map_err(failed)?,
                    _ => None,
                };
                let issued = codes.issue(&email, &purpose).await.map_err(failed)?;
                // The model is told nothing of this: an earlier link stays closed all the same.
                if let (Issue::Sent(_), Some((id, link_hash))) = (&issued, earlier) {
                    db::table("email_code_challenges")
                        .filter(db::col("id").eq(id))
                        .update(db::values! { link_hash: link_hash })
                        .await
                        .map_err(failed)?;
                }
                // With the send limits out of reach, only an address out of wrong codes is sent nothing.
                let expected = if model.may_guess(*slot, now_exactly) {
                    Outcome::Sent
                } else {
                    Outcome::Throttled
                };
                match issued {
                    Issue::Throttled(_) => (expected, Outcome::Throttled),
                    Issue::Sent(challenge) => {
                        if challenge.link.is_some() != settings.links {
                            return Err(format!("step {index}: a link was issued against the settings"));
                        }
                        if challenge.expires_at.as_second() != now + i64::from(settings.ttl) {
                            return Err(format!("step {index}: the challenge expires at the wrong time"));
                        }
                        // Only a challenge that was really sent goes into the model.
                        if expected == Outcome::Sent {
                            let link = challenge.link.as_ref().map(|link| link.expose().to_owned());
                            let code = challenge.code.expose().to_owned();
                            model.sent(*slot, now, code, link);
                        }

                        (expected, Outcome::Sent)
                    }
                }
            }
            Step::RightCode(slot) => {
                let typed = model
                    .newest_code(*slot)
                    .map_or("AAAAAA".to_owned(), |code| code.to_lowercase());
                typed_code(&mut model, *slot, typed).await?
            }
            Step::WrongCode(slot) => {
                let typed = near_miss(model.newest_code(*slot).as_deref(), &in_force[slot.1]);
                typed_code(&mut model, *slot, typed).await?
            }
            Step::CodeInTransaction { slot, right } => {
                let newest = model.newest_code(*slot);
                let typed = if *right {
                    newest.map_or("AAAAAA".to_owned(), |code| code.to_lowercase())
                } else {
                    near_miss(newest.as_deref(), &in_force[slot.1])
                };
                let (email, purpose) = address(*slot);
                let checked = db::transaction(async |_| codes.verify_code(&email, &purpose, &typed).await).await;

                if in_force[0].join_transactions {
                    let actual = verdict(checked.map_err(failed)?);
                    (model.type_code(*slot, now, now_exactly, &typed), actual)
                } else {
                    // The model is left alone: a check that was refused must count nothing.
                    (Outcome::NotChecked, checked.map_or(Outcome::NotChecked, verdict))
                }
            }
            Step::Gibberish(slot) => typed_code(&mut model, *slot, "not a code!".to_owned()).await?,
            Step::OlderCode(slot) => {
                let older = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.older_codes.last().cloned());
                typed_code(&mut model, *slot, older.unwrap_or("BBBBBB".to_owned())).await?
            }
            Step::SomeoneElsesCode { at, from } => {
                let typed = model.newest_code(*from).unwrap_or("CCCCCC".to_owned());
                typed_code(&mut model, *at, typed).await?
            }
            Step::RightLink(slot) => {
                let link = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.newest.as_ref()?.link.clone());
                opened_link(&mut model, slot.1, link.unwrap_or("f".repeat(43))).await?
            }
            Step::LinkInTransaction { slot, right } => {
                let newest = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.newest.as_ref()?.link.clone());
                let token = newest.filter(|_| *right).unwrap_or("9".repeat(43));
                let uri = LINK_IN_TRANSACTION_ROUTE
                    .replace("{purpose}", PURPOSES[slot.1])
                    .replace("{token}", &token);
                let response = app.post(uri).await;
                let actual = answered(response.status().as_u16(), &response.text())?;

                if in_force[0].join_transactions {
                    (model.open_link(now, &token, slot.1), actual)
                } else {
                    // The model is left alone: a link that was refused must stay open.
                    (Outcome::NotChecked, actual)
                }
            }
            Step::OlderLink(slot) => {
                let link = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.older_links.last().cloned());
                opened_link(&mut model, slot.1, link.unwrap_or("e".repeat(43))).await?
            }
            Step::UnknownLink => opened_link(&mut model, 0, "0".repeat(43)).await?,
            Step::LinkForOtherPurpose(slot) => {
                let link = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.newest.as_ref()?.link.clone());
                opened_link(&mut model, 1 - slot.1, link.unwrap_or("b".repeat(43))).await?
            }
            Step::ShowLink { slot, older, elsewhere } => {
                let link = model.inboxes.get(slot).and_then(|inbox| {
                    if *older {
                        inbox.older_links.last().cloned()
                    } else {
                        inbox.newest.as_ref()?.link.clone()
                    }
                });
                let link = link.unwrap_or("c".repeat(43));
                let purpose = if *elsewhere { 1 - slot.1 } else { slot.1 };
                let response = app.request(Method::GET, link_uri(purpose, &link)).await;
                let body = response.text();
                let actual = match body.split(' ').collect::<Vec<_>>().as_slice() {
                    [CONFIRM_PAGE] if response.status() == 200 => Outcome::Showed(None),
                    [CONFIRM_PAGE, email] if response.status() == 200 => {
                        Outcome::Showed(EMAILS.iter().position(|known| known == email))
                    }
                    _ => {
                        return Err(format!(
                            "step {index}: the link page answered {}: {body}",
                            response.status()
                        ));
                    }
                };

                // The model is left alone: showing the page must not use up the link or the code.
                (model.show_link(now, &link, purpose), actual)
            }
            Step::LinkByOtherMethod(slot, method) => {
                let link = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.newest.as_ref()?.link.clone());
                let actual = requested(OTHER_METHODS[*method].clone(), slot.1, &link.unwrap_or("d".repeat(43))).await?;

                // The model is left alone: a refused request must not use up the link or the code.
                (Outcome::Refused, actual)
            }
            Step::Wait(seconds) => {
                app.travel(seconds.seconds());
                (Outcome::Waited, Outcome::Waited)
            }
            Step::Purge => (model.purge(now), Outcome::Purged(codes.purge().await.map_err(failed)?)),
        };

        if expected != actual {
            return Err(format!(
                "step {index} ({step:?}) at +{}s: the model expects {expected:?} but the service gave {actual:?}",
                now - start
            ));
        }
    }

    Ok(())
}
