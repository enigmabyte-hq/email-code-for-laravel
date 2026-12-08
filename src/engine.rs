//! Issuing and redeeming challenges over any [`Store`].

use crate::identity::{Email, Purpose};
use crate::policy::{InsecurePolicy, Policy, Redemption};
use crate::resend::{Resend, ResendPolicy, Throttle, UnixSeconds};
use crate::secret::{Code, Hasher, LinkToken};

/// A challenge to save.
#[derive(Debug)]
pub struct NewChallenge<'a> {
    /// The address it is sent to.
    pub email: &'a Email,
    /// What it allows.
    pub purpose: &'a Purpose,
    /// Keyed hash of the code.
    pub code_hash: &'a str,
    /// Keyed hash of the link token, when the challenge carries a link.
    pub link_hash: Option<&'a str>,
    /// When it was made.
    pub created_at: UnixSeconds,
    /// When it stops being redeemable.
    pub expires_at: UnixSeconds,
}

/// The newest challenge for an address and purpose, after one more attempt was counted on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    /// The challenge's identifier.
    pub id: i64,
    /// The stored hash of its code.
    pub code_hash: String,
    /// Attempts counted so far, this one included.
    pub attempts: i64,
}

/// The newest challenge for an address and purpose, as it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Whether its code can still be redeemed, expiry and attempts aside.
    pub code_open: bool,
    /// Attempts counted so far.
    pub attempts: i64,
    /// When it stops being redeemable.
    pub expires_at: UnixSeconds,
}

/// Where challenges are kept.
///
/// Every method must be atomic by itself: two calls racing on the same challenge must behave as if
/// one ran entirely before the other. The engine relies on that instead of holding locks across calls.
#[allow(async_fn_in_trait)]
pub trait Store {
    /// What can go wrong reaching the store.
    type Error;

    /// Saves `new` unless `resend` refuses it given the challenges already created for the same
    /// address and purpose, and closes every earlier challenge for them when it saves. The check
    /// and the save are one step, so two racing requests can't both pass the check.
    async fn open(&self, new: NewChallenge<'_>, resend: &ResendPolicy) -> Result<Resend, Self::Error>;

    /// Counts one attempt on the newest challenge for the address and purpose and returns it, but
    /// only when its code is open, it hasn't expired at `now`, and it had fewer than `max_attempts`.
    async fn count_attempt(
        &self,
        email: &Email,
        purpose: &Purpose,
        now: UnixSeconds,
        max_attempts: i64,
    ) -> Result<Option<Attempt>, Self::Error>;

    /// Closes the challenge's code, and its link too when `close_link`. Returns whether this call
    /// was the one that closed the code.
    async fn spend_code(&self, id: i64, close_link: bool) -> Result<bool, Self::Error>;

    /// Closes both the code and the link of a challenge.
    async fn burn(&self, id: i64) -> Result<(), Self::Error>;

    /// Closes the open, unexpired link with this hash, and its challenge's code too when
    /// `close_code`. Returns who it was for when this call was the one that closed it.
    async fn spend_link(
        &self,
        link_hash: &str,
        now: UnixSeconds,
        close_code: bool,
    ) -> Result<Option<(Email, Purpose)>, Self::Error>;

    /// The newest challenge for the address and purpose.
    async fn latest(&self, email: &Email, purpose: &Purpose) -> Result<Option<Snapshot>, Self::Error>;

    /// Deletes challenges created before `before` and returns how many.
    async fn purge(&self, before: UnixSeconds) -> Result<u64, Self::Error>;
}

/// The secrets of a challenge that was just issued. This is the only time they exist in the clear:
/// put them in the email and drop them.
#[derive(Debug)]
pub struct Challenge {
    /// The code to show.
    pub code: Code,
    /// The token to build the magic link from, when the policy has links on.
    pub link: Option<LinkToken>,
    /// When both stop working.
    pub expires_at: UnixSeconds,
}

/// What came of asking for a challenge.
#[derive(Debug)]
pub enum Issue {
    /// It was saved. Send it.
    Sent(Challenge),
    /// The address was sent one too recently or too often. Nothing was saved.
    Throttled {
        /// Which limit refused it.
        reason: Throttle,
        /// Seconds until a new one would be allowed.
        retry_after: u32,
    },
}

/// Why a code or link was not accepted.
///
/// This is for logs and metrics. Show the person [`Rejection::MESSAGE`] whatever the reason, so the
/// reply doesn't tell a guesser which part was wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// The code or link doesn't match.
    Wrong,
    /// It matched nothing open because the challenge ran out of time.
    Expired,
    /// Too many wrong codes were tried and the challenge was burned.
    LockedOut,
    /// It was redeemed before, or a newer challenge replaced it.
    AlreadyUsed,
    /// No challenge was ever issued for this address and purpose.
    NoChallenge,
}

impl Rejection {
    /// The one message to show for every rejection.
    pub const MESSAGE: &'static str = "This code is invalid or has expired. Request a new one.";
}

/// Whether a code or link was accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// It was, and can't be used again. The address and purpose are the ones it was issued for.
    Accepted {
        /// The proven address.
        email: Email,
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
}

/// What can go wrong issuing or redeeming, apart from a rejection.
#[derive(Debug, thiserror::Error)]
pub enum Error<S> {
    /// The store failed.
    #[error("the challenge store failed")]
    Store(#[source] S),
    /// The operating system couldn't provide random bytes.
    #[error("the operating system couldn't provide random bytes: {0}")]
    Randomness(getrandom::Error),
}

/// Issues and redeems challenges under one policy.
#[derive(Debug, Clone)]
pub struct Engine<S> {
    store: S,
    hasher: Hasher,
    policy: Policy,
}

impl<S: Store> Engine<S> {
    /// Builds an engine, refusing a policy whose codes could be guessed.
    pub fn new(store: S, hasher: Hasher, policy: Policy) -> Result<Self, InsecurePolicy> {
        policy.validate()?;

        Ok(Self { store, hasher, policy })
    }

    /// The policy in force.
    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    /// The store challenges are kept in.
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Makes a new challenge for the address, closing any earlier one, unless the resend limits refuse.
    pub async fn issue(&self, email: &Email, purpose: &Purpose, now: UnixSeconds) -> Result<Issue, Error<S::Error>> {
        let code = Code::generate(&self.policy).map_err(Error::Randomness)?;
        let link = self
            .policy
            .links
            .then(LinkToken::generate)
            .transpose()
            .map_err(Error::Randomness)?;

        let code_hash = self.hasher.code(email, purpose, &code);
        let link_hash = link.as_ref().map(|link| self.hasher.link(link));
        let expires_at = now + i64::from(self.policy.ttl);

        let new = NewChallenge {
            email,
            purpose,
            code_hash: code_hash.as_str(),
            link_hash: link_hash.as_ref().map(crate::secret::Digest::as_str),
            created_at: now,
            expires_at,
        };

        match self.store.open(new, &self.policy.resend).await.map_err(Error::Store)? {
            Resend::Allowed => Ok(Issue::Sent(Challenge { code, link, expires_at })),
            Resend::Denied { reason, retry_after } => Ok(Issue::Throttled { reason, retry_after }),
        }
    }

    /// Redeems what a person typed as the code sent to the address.
    ///
    /// Every call that reaches an open challenge counts as an attempt before the code is compared,
    /// so racing guesses can't get more tries than the policy allows.
    pub async fn verify_code(
        &self,
        email: &Email,
        purpose: &Purpose,
        input: &str,
        now: UnixSeconds,
    ) -> Result<Verdict, Error<S::Error>> {
        let max_attempts = i64::from(self.policy.max_attempts);
        let attempt = self
            .store
            .count_attempt(email, purpose, now, max_attempts)
            .await
            .map_err(Error::Store)?;

        let Some(attempt) = attempt else {
            return self.why_closed(email, purpose, now).await.map(Verdict::Rejected);
        };

        let matches = Code::from_input(input, &self.policy)
            .is_some_and(|code| self.hasher.code(email, purpose, &code).matches(&attempt.code_hash));

        if !matches {
            if attempt.attempts >= max_attempts {
                self.store.burn(attempt.id).await.map_err(Error::Store)?;
            }

            return Ok(Verdict::Rejected(Rejection::Wrong));
        }

        let close_link = self.policy.redemption == Redemption::Once;
        if !self
            .store
            .spend_code(attempt.id, close_link)
            .await
            .map_err(Error::Store)?
        {
            return Ok(Verdict::Rejected(Rejection::AlreadyUsed));
        }

        Ok(Verdict::Accepted {
            email: email.clone(),
            purpose: purpose.clone(),
        })
    }

    /// Redeems a magic-link token. The verdict names the address and purpose the link was sent for.
    ///
    /// Call this from a request the person makes on purpose, such as a form post. Mail scanners and
    /// browsers follow links on their own, and a link that signs in on `GET` is spent by them.
    pub async fn verify_link(&self, input: &str, now: UnixSeconds) -> Result<Verdict, Error<S::Error>> {
        let Some(token) = LinkToken::from_input(input) else {
            return Ok(Verdict::Rejected(Rejection::Wrong));
        };

        let close_code = self.policy.redemption == Redemption::Once;
        let redeemed = self
            .store
            .spend_link(self.hasher.link(&token).as_str(), now, close_code)
            .await
            .map_err(Error::Store)?;

        Ok(match redeemed {
            Some((email, purpose)) => Verdict::Accepted { email, purpose },
            None => Verdict::Rejected(Rejection::Wrong),
        })
    }

    /// Deletes challenges too old to matter to redemption or to the resend limits.
    pub async fn purge(&self, now: UnixSeconds) -> Result<u64, Error<S::Error>> {
        let keep = i64::from(self.policy.resend.memory().max(self.policy.ttl));

        self.store.purge(now - keep).await.map_err(Error::Store)
    }

    async fn why_closed(
        &self,
        email: &Email,
        purpose: &Purpose,
        now: UnixSeconds,
    ) -> Result<Rejection, Error<S::Error>> {
        let latest = self.store.latest(email, purpose).await.map_err(Error::Store)?;

        Ok(match latest {
            None => Rejection::NoChallenge,
            Some(latest) if latest.attempts >= i64::from(self.policy.max_attempts) => Rejection::LockedOut,
            Some(latest) if !latest.code_open => Rejection::AlreadyUsed,
            Some(latest) if latest.expires_at <= now => Rejection::Expired,
            Some(_) => Rejection::AlreadyUsed,
        })
    }
}
