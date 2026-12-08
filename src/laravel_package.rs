//! The Laravel for Rust package: configuration, service, storage, migration and prune command.

use laravel::config::{Config, Env, Section};
use laravel::console::{Console, command};
use laravel::container::{Container, Inject, Registrar};
use laravel::crypt::Encrypter;
use laravel::db::{self, Driver};
use laravel::foundation::ServiceProvider;

use crate::engine::{Attempt, Engine, Error, Issue, NewChallenge, Snapshot, Store, Verdict};
use crate::identity::{Email, Purpose};
use crate::policy::{Policy, Redemption};
use crate::resend::{Resend, ResendPolicy, UnixSeconds};
use crate::secret::Hasher;

laravel::db::migrations!(fn migrations = "database/migrations");

/// The package's settings, read from the environment. Override any of them in `with_config`.
#[derive(Clone, Debug, Section)]
pub struct EmailCodeConfig {
    /// Characters in a code.
    #[env("EMAIL_CODE_LENGTH", default = 6)]
    pub code_length: usize,
    /// The characters codes are drawn from: distinct ASCII capitals and digits.
    #[env("EMAIL_CODE_ALPHABET", default = "ABCDEFGHJKMNPQRSTUVWXYZ23456789")]
    pub alphabet: String,
    /// Seconds a code or link stays redeemable.
    #[env("EMAIL_CODE_TTL", default = 900)]
    pub ttl: u32,
    /// Wrong codes allowed before a challenge is burned.
    #[env("EMAIL_CODE_MAX_ATTEMPTS", default = 5)]
    pub max_attempts: u32,
    /// Whether each challenge also carries a magic-link token.
    #[env("EMAIL_CODE_LINKS", default = false)]
    pub links: bool,
    /// Whether the code and the link each work once, instead of the first use closing both.
    #[env("EMAIL_CODE_EACH_SECRET_ONCE", default = false)]
    pub each_secret_once: bool,
    /// Seconds to wait after the first send to an address.
    #[env("EMAIL_CODE_RESEND_COOLDOWN", default = 30)]
    pub resend_cooldown: u32,
    /// What the wait is multiplied by for each further send.
    #[env("EMAIL_CODE_RESEND_COOLDOWN_FACTOR", default = 2)]
    pub resend_cooldown_factor: u32,
    /// The longest wait between two sends, in seconds.
    #[env("EMAIL_CODE_RESEND_COOLDOWN_MAX", default = 900)]
    pub resend_cooldown_max: u32,
    /// Length of the rolling window that caps sends, in seconds.
    #[env("EMAIL_CODE_RESEND_WINDOW", default = 3600)]
    pub resend_window: u32,
    /// Sends allowed to one address in one window.
    #[env("EMAIL_CODE_RESEND_MAX", default = 5)]
    pub resend_max: u32,
    /// Whether the scheduler deletes old challenges every hour.
    #[env("EMAIL_CODE_PRUNE", default = true)]
    pub prune: bool,
}

impl EmailCodeConfig {
    /// The policy these settings describe.
    #[must_use]
    pub fn policy(&self) -> Policy {
        Policy {
            code_length: self.code_length,
            alphabet: self.alphabet.clone(),
            ttl: self.ttl,
            max_attempts: self.max_attempts,
            links: self.links,
            redemption: if self.each_secret_once {
                Redemption::EachSecret
            } else {
                Redemption::Once
            },
            resend: ResendPolicy {
                cooldown_base: self.resend_cooldown,
                cooldown_factor: self.resend_cooldown_factor,
                cooldown_max: self.resend_cooldown_max,
                window: self.resend_window,
                max_sends: self.resend_max,
            },
        }
    }
}

/// Registers the package: its settings, the [`EmailCodes`] service, the `email_code_challenges`
/// migration, and the `email-code:purge` command with its hourly schedule. The application won't
/// boot with settings under which codes could be guessed, or without an `APP_KEY`.
pub struct EmailCodeServiceProvider;

impl ServiceProvider for EmailCodeServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        app.discover(env!("CARGO_CRATE_NAME"));
        app.migrations().add(migrations());
        app.singleton(async |app| EmailCodes::from_config(app.config()));

        if app.config().section::<EmailCodeConfig>().prune {
            app.schedule().command("email-code:purge").hourly();
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        EmailCodes::from_config(app.config()).map(|_| ())
    }
}

/// Delete challenges that are too old to redeem or to count against the resend limits.
#[command("email-code:purge")]
pub async fn purge(console: &mut Console, codes: Inject<EmailCodes>) -> laravel::Result<()> {
    let deleted = codes.purge().await?;

    console.info(format!("Deleted {deleted} old email code challenges."));

    Ok(())
}

/// Issues and redeems challenges in the application's database, on the application's clock.
///
/// Queries run on whichever connection is the default where you call a method, so a call made
/// inside `db::using_connection(..)` or a transaction uses that connection or joins that transaction.
#[derive(Clone, Debug)]
pub struct EmailCodes {
    engine: Engine<DatabaseStore>,
}

impl EmailCodes {
    fn from_config(config: &Config) -> laravel::Result<Self> {
        let encrypter = Encrypter::from_config(&config.app)
            .map_err(|error| laravel::abort_with(500, format!("email-code-for-laravel needs APP_KEY: {error}")))?;
        let hasher = Hasher::new(encrypter.key())
            .map_err(|error| laravel::abort_with(500, format!("email-code-for-laravel: {error}")))?;
        let engine = Engine::new(DatabaseStore, hasher, config.section::<EmailCodeConfig>().policy())
            .map_err(|error| laravel::abort_with(500, format!("email-code-for-laravel: {error}")))?;

        Ok(Self { engine })
    }

    /// The policy in force.
    #[must_use]
    pub fn policy(&self) -> &Policy {
        self.engine.policy()
    }

    /// Makes a new challenge for the address and closes any earlier one, unless it was sent one
    /// too recently or too often. Send the returned code (and link) yourself.
    pub async fn issue(&self, email: &Email, purpose: &Purpose) -> laravel::Result<Issue> {
        self.engine.issue(email, purpose, now()).await.map_err(into_laravel)
    }

    /// Redeems what a person typed as the code sent to the address.
    pub async fn verify_code(&self, email: &Email, purpose: &Purpose, input: &str) -> laravel::Result<Verdict> {
        self.engine
            .verify_code(email, purpose, input, now())
            .await
            .map_err(into_laravel)
    }

    /// Redeems a magic-link token. Call it from a `POST` the person makes on purpose, never from
    /// the `GET` the email links to: mail scanners follow links and would spend it.
    pub async fn verify_link(&self, token: &str) -> laravel::Result<Verdict> {
        self.engine.verify_link(token, now()).await.map_err(into_laravel)
    }

    /// Deletes challenges too old to redeem or to count against the resend limits.
    pub async fn purge(&self) -> laravel::Result<u64> {
        self.engine.purge(now()).await.map_err(into_laravel)
    }
}

fn now() -> UnixSeconds {
    laravel::now().timestamp().as_second()
}

fn into_laravel(error: Error<laravel::Error>) -> laravel::Error {
    match error {
        Error::Store(error) => error,
        Error::Randomness(error) => laravel::abort_with(500, format!("email-code-for-laravel: {error}")),
    }
}

/// Keeps challenges in the `email_code_challenges` table. Works on `PostgreSQL` and `SQLite`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DatabaseStore;

#[derive(db::FromRow)]
struct AttemptRow {
    id: i64,
    code_hash: String,
    attempts: i64,
}

#[derive(db::FromRow)]
struct SnapshotRow {
    code_hash: Option<String>,
    attempts: i64,
    expires_at: i64,
}

#[derive(db::FromRow)]
struct OwnerRow {
    email: String,
    purpose: String,
}

impl Store for DatabaseStore {
    type Error = laravel::Error;

    async fn open(&self, new: NewChallenge<'_>, resend: &ResendPolicy) -> laravel::Result<Resend> {
        let (email, purpose) = (new.email.as_str(), new.purpose.as_str());
        let (code_hash, link_hash) = (new.code_hash, new.link_hash);
        let (created_at, expires_at) = (new.created_at, new.expires_at);
        let since = created_at - i64::from(resend.memory());

        db::transaction(async |tx| {
            match tx.driver() {
                // Two requests for one address wait for each other here, so both can't pass the
                // resend check on the same count. SQLite allows one writer at a time already.
                Driver::Postgres => {
                    let lock = format!("email-code:{purpose}:{email}");
                    db::query!(tx, "SELECT pg_advisory_xact_lock(hashtextextended({lock}, 0))")
                        .statement()
                        .await?;
                }
                Driver::Sqlite => {}
                Driver::MySql | Driver::MariaDb => {
                    return Err(laravel::abort_with(
                        500,
                        "email-code-for-laravel supports PostgreSQL and SQLite, not MySQL or MariaDB",
                    ));
                }
            }

            let sends = db::query!(
                tx,
                "SELECT created_at FROM email_code_challenges
                 WHERE email = {email} AND purpose = {purpose} AND created_at > {since}"
            )
            .select_as::<i64>()
            .await?;

            let decision = resend.decide(&sends, created_at);
            if decision != Resend::Allowed {
                return Ok(decision);
            }

            db::query!(
                tx,
                "UPDATE email_code_challenges SET code_hash = NULL, link_hash = NULL
                 WHERE email = {email} AND purpose = {purpose}
                   AND (code_hash IS NOT NULL OR link_hash IS NOT NULL)"
            )
            .update()
            .await?;

            db::query!(
                tx,
                "INSERT INTO email_code_challenges
                    (email, purpose, code_hash, link_hash, attempts, created_at, expires_at)
                 VALUES ({email}, {purpose}, {code_hash}, {link_hash}, 0, {created_at}, {expires_at})"
            )
            .insert()
            .await?;

            Ok(Resend::Allowed)
        })
        .await
    }

    async fn count_attempt(
        &self,
        email: &Email,
        purpose: &Purpose,
        now: UnixSeconds,
        max_attempts: i64,
    ) -> laravel::Result<Option<Attempt>> {
        let (email, purpose) = (email.as_str(), purpose.as_str());

        let row = db::query!(
            "UPDATE email_code_challenges SET attempts = attempts + 1
             WHERE id = (SELECT MAX(id) FROM email_code_challenges WHERE email = {email} AND purpose = {purpose})
               AND code_hash IS NOT NULL AND expires_at > {now} AND attempts < {max_attempts}
             RETURNING id, code_hash, attempts"
        )
        .update_returning_as::<AttemptRow>()
        .await?;

        Ok(row.map(|row| Attempt {
            id: row.id,
            code_hash: row.code_hash,
            attempts: row.attempts,
        }))
    }

    async fn spend_code(&self, id: i64, close_link: bool) -> laravel::Result<bool> {
        let spent = if close_link {
            db::query!(
                "UPDATE email_code_challenges SET code_hash = NULL, link_hash = NULL
                 WHERE id = {id} AND code_hash IS NOT NULL"
            )
            .update()
            .await?
        } else {
            db::query!("UPDATE email_code_challenges SET code_hash = NULL WHERE id = {id} AND code_hash IS NOT NULL")
                .update()
                .await?
        };

        Ok(spent == 1)
    }

    async fn burn(&self, id: i64) -> laravel::Result<()> {
        db::query!("UPDATE email_code_challenges SET code_hash = NULL, link_hash = NULL WHERE id = {id}")
            .update()
            .await?;

        Ok(())
    }

    async fn spend_link(
        &self,
        link_hash: &str,
        now: UnixSeconds,
        close_code: bool,
    ) -> laravel::Result<Option<(Email, Purpose)>> {
        let row = if close_code {
            db::query!(
                "UPDATE email_code_challenges SET link_hash = NULL, code_hash = NULL
                 WHERE link_hash = {link_hash} AND expires_at > {now}
                 RETURNING email, purpose"
            )
            .update_returning_as::<OwnerRow>()
            .await?
        } else {
            db::query!(
                "UPDATE email_code_challenges SET link_hash = NULL
                 WHERE link_hash = {link_hash} AND expires_at > {now}
                 RETURNING email, purpose"
            )
            .update_returning_as::<OwnerRow>()
            .await?
        };

        let Some(row) = row else { return Ok(None) };
        let stored = |what| laravel::abort_with(500, format!("email_code_challenges holds an unusable {what}"));

        Ok(Some((
            Email::parse(&row.email).map_err(|_| stored("email"))?,
            Purpose::new(&row.purpose).map_err(|_| stored("purpose"))?,
        )))
    }

    async fn latest(&self, email: &Email, purpose: &Purpose) -> laravel::Result<Option<Snapshot>> {
        let (email, purpose) = (email.as_str(), purpose.as_str());

        let row = db::query!(
            "SELECT code_hash, attempts, expires_at FROM email_code_challenges
             WHERE id = (SELECT MAX(id) FROM email_code_challenges WHERE email = {email} AND purpose = {purpose})"
        )
        .select_one_as::<SnapshotRow>()
        .await?;

        Ok(row.map(|row| Snapshot {
            code_open: row.code_hash.is_some(),
            attempts: row.attempts,
            expires_at: row.expires_at,
        }))
    }

    async fn purge(&self, before: UnixSeconds) -> laravel::Result<u64> {
        db::query!("DELETE FROM email_code_challenges WHERE created_at < {before}")
            .delete()
            .await
    }
}
