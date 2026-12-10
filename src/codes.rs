//! Issuing and redeeming challenges.

use laravel::config::Config;
use laravel::crypt::Encrypter;
use laravel::db::{self, col, values};
use laravel::prelude::*;
use laravel::rate_limit::{self, Limit, TooManyAttempts};
use laravel::time::Timestamp;

use crate::config::{EmailCodeConfig, InsecureConfig};
use crate::identity::{Email, Purpose, VerifiedEmail};
use crate::link::SubmittedLink;
use crate::secret::{Code, Hasher, LinkToken};

const TABLE: &str = "email_code_challenges";

/// The secrets of a challenge that was just issued. This is the only time they exist in the clear:
/// put them in the email and drop them.
#[derive(Debug)]
#[non_exhaustive]
pub struct Challenge {
    /// The code to show.
    pub code: Code,
    /// The token to build the magic link from, when links are turned on.
    pub link: Option<LinkToken>,
    /// When both stop working.
    pub expires_at: Timestamp,
}

/// What came of asking for a challenge.
///
/// Dropping it without looking fails to compile under `deny(unused_must_use)`, and warns
/// otherwise:
///
/// ```compile_fail
/// #![deny(unused_must_use)]
/// use email_code_for_laravel::{Email, EmailCodes, Purpose};
///
/// async fn send(codes: &EmailCodes, email: &Email) -> laravel::Result<()> {
///     codes.issue(email, &Purpose::sign_in()).await?;
///     Ok(())
/// }
/// ```
#[derive(Debug)]
#[must_use = "a challenge that was sent holds the code to email, and a throttled one says how long to wait"]
pub enum Issue {
    /// It was saved. Send it.
    Sent(Challenge),
    /// The address was sent one too recently or too often. Nothing was saved.
    Throttled(TooManyAttempts),
}

/// Why a code or link was not accepted.
///
/// This is for logs and metrics. Show the person [`Rejection::MESSAGE`] whatever the reason, so the
/// reply doesn't tell a guesser which part was wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Rejection {
    /// The code or link doesn't match.
    Wrong,
    /// The challenge ran out of time.
    Expired,
    /// Too many wrong codes were tried and the challenge was burned.
    LockedOut,
    /// It was redeemed before, or a newer email replaced it.
    AlreadyUsed,
    /// There is no challenge for this address and purpose.
    NoChallenge,
}

impl Rejection {
    /// The one message to show for every rejection.
    pub const MESSAGE: &'static str = "This code is invalid or has expired. Request a new one.";
}

/// Whether a code or link was accepted.
///
/// Dropping it without looking fails to compile under `deny(unused_must_use)`, and warns
/// otherwise:
///
/// ```compile_fail
/// #![deny(unused_must_use)]
/// use email_code_for_laravel::{Email, EmailCodes, Purpose};
///
/// async fn verify(codes: &EmailCodes, email: &Email, typed: &str) -> laravel::Result<()> {
///     codes.verify_code(email, &Purpose::sign_in(), typed).await?;
///     Ok(())
/// }
/// ```
///
/// The same function compiles once it looks at the verdict:
///
/// ```
/// #![deny(unused_must_use)]
/// use email_code_for_laravel::{Email, EmailCodes, Purpose};
///
/// async fn verify(codes: &EmailCodes, email: &Email, typed: &str) -> laravel::Result<bool> {
///     Ok(codes.verify_code(email, &Purpose::sign_in(), typed).await?.is_accepted())
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use = "the verdict says whether the code or link was accepted"]
pub enum Verdict {
    /// It was, and can't be used again. The address and purpose are the ones it was issued for.
    Accepted {
        /// The address the code or link was sent to.
        email: VerifiedEmail,
        /// What the challenge allows.
        purpose: Purpose,
    },
    /// It wasn't.
    Rejected(Rejection),
}

impl Verdict {
    /// Whether the code or link was accepted.
    #[must_use]
    pub fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }

    /// The address whose owner redeemed the code or link, or `None` for a rejection.
    ///
    /// ```
    /// use email_code_for_laravel::{Email, EmailCodes, Purpose, VerifiedEmail};
    ///
    /// async fn verify(codes: &EmailCodes, email: &Email, typed: &str) -> laravel::Result<Option<VerifiedEmail>> {
    ///     Ok(codes.verify_code(email, &Purpose::sign_in(), typed).await?.accepted())
    /// }
    /// ```
    #[must_use]
    pub fn accepted(self) -> Option<VerifiedEmail> {
        match self {
            Self::Accepted { email, .. } => Some(email),
            Self::Rejected(_) => None,
        }
    }
}

#[derive(db::FromRow)]
struct Row {
    id: i64,
    email: String,
    code_hash: Option<String>,
    attempts: i64,
    max_attempts: Option<i64>,
    expires_at: i64,
}

/// Makes the transaction wait its turn for the matching rows by writing to them first.
///
/// `SELECT .. FOR UPDATE` alone isn't enough everywhere: SQLite has no row locks, and two of its
/// transactions that both read and then write can't both go on, so one fails. A write that
/// changes nothing takes SQLite's write lock up front, and a row lock on the other databases.
async fn claim(rows: impl db::IntoCondition) -> laravel::Result<()> {
    db::table(TABLE)
        .filter(rows)
        .update(values! { attempts: col("attempts") })
        .await?;

    Ok(())
}

/// The challenge whose link has this hash, while the link is open for this purpose.
fn open_link(link_hash: &str, purpose: &Purpose, now: i64) -> db::Condition {
    col("link_hash").eq(link_hash) & col("purpose").eq(purpose.as_str()) & col("expires_at").gt(now)
}

/// An address read back from the table, which only ever holds parsed ones.
fn stored_email(email: &str) -> laravel::Result<Email> {
    Email::parse(email).map_err(|_| laravel::abort_with(500, format!("{TABLE} holds an unusable email")))
}

/// The error for a code checked inside a transaction the caller opened, when the settings don't
/// allow it.
fn inside_a_transaction() -> laravel::Error {
    laravel::abort_with(
        500,
        "email-code-for-laravel: verify_code was called inside a database transaction. Call it outside the \
         transaction, or set EMAIL_CODE_JOIN_TRANSACTIONS=true if the transaction always commits after a \
         rejected code.",
    )
}

/// Issues and redeems challenges in the application's database, on the application's clock.
///
/// Queries run on the connection named by [`connection`](EmailCodeConfig::connection)
/// (`EMAIL_CODE_CONNECTION`), or on whichever connection is the default where you call a method
/// when none is named. Sending and links join a transaction that is open there.
/// [`verify_code`](Self::verify_code) returns an error inside one, unless
/// [`join_transactions`](EmailCodeConfig::join_transactions) is on.
#[derive(Clone, Debug)]
pub struct EmailCodes {
    config: EmailCodeConfig,
    hasher: Hasher,
}

impl EmailCodes {
    pub(crate) fn from_config(config: &Config) -> laravel::Result<Self> {
        let fail = |error: &dyn std::fmt::Display| laravel::abort_with(500, format!("email-code-for-laravel: {error}"));
        let settings = config.section::<EmailCodeConfig>().clone();
        settings.validate().map_err(|error| fail(&error))?;
        let encrypter = Encrypter::from_config(&config.app).map_err(|error| fail(&error))?;

        Ok(Self {
            config: settings,
            hasher: Hasher::new(encrypter.key()),
        })
    }

    /// The same service under other settings, for a purpose that needs its own: a longer code
    /// or a shorter life for something sensitive, say. The settings pass the same check the
    /// application's do at boot.
    pub fn with_config(&self, config: EmailCodeConfig) -> Result<Self, InsecureConfig> {
        config.validate()?;

        Ok(Self {
            config,
            hasher: self.hasher.clone(),
        })
    }

    /// The settings in force.
    #[must_use]
    pub fn config(&self) -> &EmailCodeConfig {
        &self.config
    }

    /// Makes a new challenge for the address and closes any earlier one, unless it was sent one
    /// too recently or too often. Send the returned code (and link) yourself.
    pub async fn issue(&self, email: &Email, purpose: &Purpose) -> laravel::Result<Issue> {
        self.on_connection(self.issue_there(email, purpose)).await
    }

    async fn issue_there(&self, email: &Email, purpose: &Purpose) -> laravel::Result<Issue> {
        if let Err(throttled) = self.take_a_send(email, purpose).await? {
            return Ok(Issue::Throttled(throttled));
        }

        let code = Code::generate(&self.config);
        let link = self.config.links.then(LinkToken::generate);
        let code_hash = self.hasher.code(email, purpose, &code);
        let link_hash = link.as_ref().map(|link| self.hasher.link(link));
        let recipient = self.hasher.recipient(email, purpose);
        let expires_at = laravel::now().timestamp().as_second() + i64::from(self.config.ttl);

        db::transaction_with_attempts(self.config.transaction_attempts, async |_| {
            db::table(TABLE)
                .filter(col("recipient").eq(recipient.as_str()))
                .update(values! { code_hash: None::<String>, link_hash: None::<String> })
                .await?;

            db::table(TABLE)
                .insert(values! {
                    recipient: recipient.as_str(),
                    email: email.as_str(),
                    purpose: purpose.as_str(),
                    code_hash: code_hash.as_str(),
                    link_hash: link_hash.as_deref(),
                    attempts: 0_i64,
                    max_attempts: i64::from(self.config.max_attempts),
                    expires_at: expires_at,
                })
                .await?;

            Ok(())
        })
        .await?;

        Ok(Issue::Sent(Challenge {
            code,
            link,
            expires_at: Timestamp::from_second(expires_at)?,
        }))
    }

    /// Redeems what a person typed as the code sent to the address. Spaces, hyphens and lowercase
    /// are fine.
    ///
    /// The newest challenge is locked while it is checked, so racing guesses are counted one at a
    /// time and can't get more tries than allowed, and a code can't be redeemed twice.
    ///
    /// # Errors
    ///
    /// Returns an error, and checks nothing, when it is called inside a database transaction the
    /// caller opened, such as in a `db::transaction` closure. Call it outside the transaction, or
    /// turn on [`join_transactions`](EmailCodeConfig::join_transactions)
    /// (`EMAIL_CODE_JOIN_TRANSACTIONS=true`) if that transaction always commits after a rejected
    /// code. Also fails when the database or the cache store does.
    pub async fn verify_code(&self, email: &Email, purpose: &Purpose, input: &str) -> laravel::Result<Verdict> {
        self.on_connection(self.verify_code_there(email, purpose, input)).await
    }

    async fn verify_code_there(&self, email: &Email, purpose: &Purpose, input: &str) -> laravel::Result<Verdict> {
        let now = laravel::now().timestamp().as_second();
        let typed = Code::from_input(input, &self.config);
        // Rows are found by a keyed hash of the address and purpose, never by the address itself,
        // so a database that compares text loosely can't mix up two addresses.
        let recipient = self.hasher.recipient(email, purpose);

        let wrong_codes = self.wrong_codes(&recipient);

        let rejection = db::transaction_with_attempts(self.config.transaction_attempts, async |tx| {
            if tx.level() > 1 && !self.config.join_transactions {
                return Err(inside_a_transaction());
            }
            if let Some((key, limit)) = &wrong_codes
                && rate_limit::check(key, *limit).await?.is_err()
            {
                return Ok(Some(Rejection::LockedOut));
            }

            claim(col("recipient").eq(recipient.as_str())).await?;
            let newest: Option<Row> = db::table(TABLE)
                .filter(col("recipient").eq(recipient.as_str()))
                .order_by(col("id").desc())
                .lock_for_update()
                .first()
                .await?;

            let Some(row) = newest else {
                return Ok(Some(Rejection::NoChallenge));
            };
            // The limit of the settings that issued the challenge, not of the service checking it.
            let max_attempts = row.max_attempts.unwrap_or(i64::from(self.config.max_attempts));
            if row.attempts >= max_attempts {
                return Ok(Some(Rejection::LockedOut));
            }
            let Some(code_hash) = row.code_hash else {
                return Ok(Some(Rejection::AlreadyUsed));
            };
            if row.expires_at <= now {
                return Ok(Some(Rejection::Expired));
            }

            let attempts = row.attempts + 1;
            let challenge = db::table(TABLE).filter(col("id").eq(row.id));
            let matches = typed
                .as_ref()
                .is_some_and(|code| self.hasher.code_matches(email, purpose, code, &code_hash));

            if !matches {
                if attempts >= max_attempts {
                    challenge
                        .update(values! { attempts: attempts, code_hash: None::<String>, link_hash: None::<String> })
                        .await?;
                } else {
                    challenge.update(values! { attempts: attempts }).await?;
                }

                return Ok(Some(Rejection::Wrong));
            }

            if self.config.each_secret_once {
                challenge
                    .update(values! { attempts: attempts, code_hash: None::<String> })
                    .await?;
            } else {
                challenge
                    .update(values! { attempts: attempts, code_hash: None::<String>, link_hash: None::<String> })
                    .await?;
            }

            Ok(None)
        })
        .await?;

        // Racing guesses can all pass the check above before any is counted here, so the count can
        // go past the cap by up to one challenge's attempts.
        if let Some((key, limit)) = &wrong_codes {
            match rejection {
                Some(Rejection::Wrong) => rate_limit::hit(key, *limit).await?,
                None => rate_limit::clear(key).await?,
                Some(_) => {}
            }
        }

        Ok(match rejection {
            Some(rejection) => Verdict::Rejected(rejection),
            None => Verdict::Accepted {
                email: VerifiedEmail::new(email.clone()),
                purpose: *purpose,
            },
        })
    }

    /// Redeems a magic-link token sent for `purpose`. A link sent for another purpose is rejected
    /// as [`Rejection::Wrong`] and stays usable where it belongs. The verdict names the address the
    /// link was sent to.
    ///
    /// It takes a [`SubmittedLink`], which a handler is only given on a route registered with
    /// [`LinkRoutes::post_link`](crate::LinkRoutes::post_link). The `GET` the email links to must
    /// not redeem anything: mail scanners and browsers follow links on their own and would spend
    /// it.
    pub async fn verify_link(&self, link: &SubmittedLink, purpose: &Purpose) -> laravel::Result<Verdict> {
        self.on_connection(self.verify_link_there(link, purpose)).await
    }

    async fn verify_link_there(&self, link: &SubmittedLink, purpose: &Purpose) -> laravel::Result<Verdict> {
        let Some(token) = LinkToken::from_input(link.token()) else {
            return Ok(Verdict::Rejected(Rejection::Wrong));
        };
        let link_hash = self.hasher.link(&token);
        let now = laravel::now().timestamp().as_second();

        let redeemed = db::transaction_with_attempts(self.config.transaction_attempts, async |_| {
            claim(col("link_hash").eq(link_hash.as_str())).await?;
            let open: Option<Row> = db::table(TABLE)
                .filter(open_link(&link_hash, purpose, now))
                .lock_for_update()
                .first()
                .await?;

            let Some(row) = open else { return Ok(None) };
            let challenge = db::table(TABLE).filter(col("id").eq(row.id));

            if self.config.each_secret_once {
                challenge.update(values! { link_hash: None::<String> }).await?;
            } else {
                challenge
                    .update(values! { link_hash: None::<String>, code_hash: None::<String> })
                    .await?;
            }

            Ok(Some(row.email))
        })
        .await?;

        let Some(email) = redeemed else {
            return Ok(Verdict::Rejected(Rejection::Wrong));
        };

        Ok(Verdict::Accepted {
            email: VerifiedEmail::new(stored_email(&email)?),
            purpose: *purpose,
        })
    }

    /// The address an unused, unexpired link for `purpose` was sent to, without using it up.
    /// `None` for any other token.
    ///
    /// For the page the email links to, as in "Sign in as ada@example.com?".
    pub async fn link_email(&self, token: &str, purpose: &Purpose) -> laravel::Result<Option<Email>> {
        self.on_connection(self.link_email_there(token, purpose)).await
    }

    async fn link_email_there(&self, token: &str, purpose: &Purpose) -> laravel::Result<Option<Email>> {
        let Some(token) = LinkToken::from_input(token) else {
            return Ok(None);
        };
        let link_hash = self.hasher.link(&token);
        let now = laravel::now().timestamp().as_second();

        let open: Option<Row> = db::table(TABLE)
            .filter(open_link(&link_hash, purpose, now))
            .first()
            .await?;

        open.map(|row| stored_email(&row.email)).transpose()
    }

    /// Deletes challenges that have expired, and returns how many.
    pub async fn purge(&self) -> laravel::Result<u64> {
        let now = laravel::now().timestamp().as_second();

        // A query takes the connection that is the default when `delete` is called, not when its
        // future is polled, so the call is made inside the future that runs on the connection.
        self.on_connection(async { db::table(TABLE).filter(col("expires_at").le(now)).delete().await })
            .await
    }

    /// Deletes every challenge sent to the address for `purpose`, used or not, and returns how
    /// many. Its codes and links stop working. The send and wrong-code counts of the address are
    /// left as they are.
    pub async fn forget(&self, email: &Email, purpose: &Purpose) -> laravel::Result<u64> {
        let recipient = self.hasher.recipient(email, purpose);

        self.on_connection(async {
            db::table(TABLE)
                .filter(col("recipient").eq(recipient.as_str()))
                .delete()
                .await
        })
        .await
    }

    /// Runs `work` with the configured connection as the default, when one is configured.
    async fn on_connection<T>(&self, work: impl Future<Output = T>) -> T {
        // On the heap, so a caller's future doesn't grow by the whole of a method's state.
        let work = Box::pin(work);

        match &self.config.connection {
            Some(connection) => db::using_connection(connection.as_str(), work).await,
            None => work.await,
        }
    }

    /// The rate limiter key and limit for an address's wrong codes, when that cap is on.
    fn wrong_codes(&self, recipient: &str) -> Option<(String, Limit)> {
        (self.config.wrong_codes_per_day > 0).then(|| {
            (
                format!("email-code:wrong:{recipient}"),
                Limit::per_day(self.config.wrong_codes_per_day),
            )
        })
    }

    /// Counts one email against the address's limits, through the framework's rate limiter. An
    /// address that has used up its wrong codes for now is sent nothing, since no code would work.
    async fn take_a_send(&self, email: &Email, purpose: &Purpose) -> laravel::Result<Result<(), TooManyAttempts>> {
        let recipient = self.hasher.recipient(email, purpose);
        if let Some((key, limit)) = self.wrong_codes(&recipient)
            && let Err(throttled) = rate_limit::check(&key, limit).await?
        {
            return Ok(Err(throttled));
        }

        let hourly = (self.config.sends_per_hour > 0).then(|| {
            (
                format!("email-code:hourly:{recipient}"),
                Limit::per_hour(self.config.sends_per_hour),
            )
        });
        let cooldown = (self.config.send_cooldown > 0).then(|| {
            let wait = i64::from(self.config.send_cooldown).seconds();
            (format!("email-code:cooldown:{recipient}"), Limit::per(1, wait))
        });

        // Look before counting, so an email refused by one limit doesn't use up the other.
        for (key, limit) in hourly.iter().chain(&cooldown) {
            if let Err(throttled) = rate_limit::check(key, *limit).await? {
                return Ok(Err(throttled));
            }
        }
        for (key, limit) in hourly.iter().chain(&cooldown) {
            if let Err(throttled) = rate_limit::attempt(key, *limit).await? {
                return Ok(Err(throttled));
            }
        }

        Ok(Ok(()))
    }
}
