//! The rules a challenge follows, and the check that refuses rules a guesser could beat.

use crate::resend::ResendPolicy;

/// The characters codes are drawn from by default: capitals and digits without the look-alikes
/// `0`/`O`, `1`/`I`/`L`.
pub const DEFAULT_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A guesser's odds of hitting a live code within its attempts are never allowed above one in this
/// many. It is a floor, not a setting.
pub const MINIMUM_SAFETY_FACTOR: u128 = 1_000_000;

/// The longest a challenge may stay redeemable, in seconds.
pub const MAXIMUM_TTL: u32 = 24 * 60 * 60;

/// What stays redeemable once one of an email's two secrets has been used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Redemption {
    /// Using the code closes the link and using the link closes the code. The default.
    Once,
    /// The code and the link each work once. A mail app often opens the link in another browser
    /// than the one waiting for the code, and this lets the waiting browser still sign in.
    EachSecret,
}

/// How codes and links are made and when they stop working.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    /// Characters in a code.
    pub code_length: usize,
    /// The characters a code is drawn from: distinct ASCII capitals and digits.
    pub alphabet: String,
    /// Seconds a challenge stays redeemable.
    pub ttl: u32,
    /// Wrong codes allowed before the challenge is burned.
    pub max_attempts: u32,
    /// Whether a challenge also carries a magic-link token.
    pub links: bool,
    /// What stays redeemable after the first redemption.
    pub redemption: Redemption,
    /// How often an address may be sent a new challenge.
    pub resend: ResendPolicy,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            code_length: 6,
            alphabet: DEFAULT_ALPHABET.to_owned(),
            ttl: 15 * 60,
            max_attempts: 5,
            links: false,
            redemption: Redemption::Once,
            resend: ResendPolicy::default(),
        }
    }
}

/// Why a [`Policy`] was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InsecurePolicy {
    /// The alphabet has a character codes can't use.
    #[error("the code alphabet may hold only ASCII capitals and digits")]
    AlphabetCharacters,
    /// The alphabet repeats a character, which would make some codes likelier than others.
    #[error("the code alphabet repeats a character")]
    AlphabetRepeats,
    /// The alphabet is too small to draw from.
    #[error("the code alphabet needs at least 2 characters")]
    AlphabetTooSmall,
    /// The code has no characters or too many to type.
    #[error("the code length must be between 1 and 64")]
    CodeLength,
    /// The time to live is zero or longer than a day.
    #[error("the time to live must be between 1 second and {MAXIMUM_TTL} seconds")]
    Ttl,
    /// No attempt is allowed, so no code could ever be redeemed.
    #[error("at least 1 attempt must be allowed")]
    Attempts,
    /// Too few possible codes for the attempts allowed.
    #[error(
        "the code can be guessed: {length} characters from an alphabet of {alphabet} with {attempts} attempts \
         gives worse than 1 in {MINIMUM_SAFETY_FACTOR} odds; use at least {needed} characters"
    )]
    Guessable {
        /// Configured code length.
        length: usize,
        /// Configured alphabet size.
        alphabet: usize,
        /// Configured attempts.
        attempts: u32,
        /// The shortest code length that would pass with this alphabet and these attempts.
        needed: usize,
    },
    /// The resend limits would never allow a send, or allow unlimited sends.
    #[error("the resend limits must allow at least 1 send per window and have a window of at least 1 second")]
    Resend,
}

impl Policy {
    /// Refuses a policy under which codes could be guessed or never redeemed.
    pub fn validate(&self) -> Result<(), InsecurePolicy> {
        let alphabet = self.alphabet.as_bytes();

        if !alphabet.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            return Err(InsecurePolicy::AlphabetCharacters);
        }
        if alphabet.iter().enumerate().any(|(i, c)| alphabet[..i].contains(c)) {
            return Err(InsecurePolicy::AlphabetRepeats);
        }
        if alphabet.len() < 2 {
            return Err(InsecurePolicy::AlphabetTooSmall);
        }
        if !(1..=64).contains(&self.code_length) {
            return Err(InsecurePolicy::CodeLength);
        }
        if !(1..=MAXIMUM_TTL).contains(&self.ttl) {
            return Err(InsecurePolicy::Ttl);
        }
        if self.max_attempts < 1 {
            return Err(InsecurePolicy::Attempts);
        }
        if self.resend.max_sends < 1 || self.resend.window < 1 {
            return Err(InsecurePolicy::Resend);
        }

        let required = MINIMUM_SAFETY_FACTOR * u128::from(self.max_attempts);
        let size = alphabet.len() as u128;
        let keyspace = |length: usize| size.checked_pow(u32::try_from(length).unwrap_or(u32::MAX));

        // An overflowing keyspace is larger than any requirement.
        if keyspace(self.code_length).is_some_and(|keyspace| keyspace < required) {
            let needed = (self.code_length..=64)
                .find(|&length| keyspace(length).is_none_or(|keyspace| keyspace >= required))
                .unwrap_or(64);

            return Err(InsecurePolicy::Guessable {
                length: self.code_length,
                alphabet: alphabet.len(),
                attempts: self.max_attempts,
                needed,
            });
        }

        Ok(())
    }
}
