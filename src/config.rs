//! The package's settings, and the check that refuses settings a guesser could beat.

use laravel::config::Section;

/// The characters codes are drawn from by default: capitals and digits without the look-alikes
/// `0`/`O`, `1`/`I`/`L`.
pub const DEFAULT_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A guesser's odds of hitting a live code within its attempts are never allowed above one in this
/// many. It is a floor, not a setting.
pub const MINIMUM_SAFETY_FACTOR: u128 = 1_000_000;

/// The longest a challenge may stay redeemable, in seconds.
pub const MAXIMUM_TTL: u32 = 86_400;

/// The package's settings, read from the environment. Override any of them in `with_config`.
#[derive(Clone, Debug, PartialEq, Eq, Section)]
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
    /// Whether the code and the link each work once, instead of the first use closing both. A mail
    /// app often opens the link in another browser than the one waiting for the code, and this
    /// lets the waiting browser still sign in.
    #[env("EMAIL_CODE_EACH_SECRET_ONCE", default = false)]
    pub each_secret_once: bool,
    /// Seconds one address waits between two emails. 0 turns the wait off.
    #[env("EMAIL_CODE_SEND_COOLDOWN", default = 30)]
    pub send_cooldown: u32,
    /// Emails one address may be sent per hour. 0 turns the cap off.
    #[env("EMAIL_CODE_SENDS_PER_HOUR", default = 5)]
    pub sends_per_hour: u32,
    /// How many times a database transaction is run when the database aborts it as the victim of
    /// a deadlock between racing requests. Each run starts over, so nothing is counted twice.
    #[env("EMAIL_CODE_TRANSACTION_ATTEMPTS", default = 5)]
    pub transaction_attempts: u32,
    /// Whether the scheduler deletes expired challenges every hour.
    #[env("EMAIL_CODE_PRUNE", default = true)]
    pub prune: bool,
}

/// Why the settings were refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum InsecureConfig {
    /// The alphabet has a character codes can't use.
    #[error("EMAIL_CODE_ALPHABET may hold only ASCII capitals and digits")]
    AlphabetCharacters,
    /// The alphabet repeats a character, which would make some codes likelier than others.
    #[error("EMAIL_CODE_ALPHABET repeats a character")]
    AlphabetRepeats,
    /// The alphabet is too small to draw from.
    #[error("EMAIL_CODE_ALPHABET needs at least 2 characters")]
    AlphabetTooSmall,
    /// The code has no characters or too many to type.
    #[error("EMAIL_CODE_LENGTH must be between 1 and 64")]
    CodeLength,
    /// The time to live is zero or longer than a day.
    #[error("EMAIL_CODE_TTL must be between 1 and {MAXIMUM_TTL} seconds")]
    Ttl,
    /// No attempt is allowed, so no code could ever be redeemed.
    #[error("EMAIL_CODE_MAX_ATTEMPTS must be at least 1")]
    Attempts,
    /// No transaction would ever be run.
    #[error("EMAIL_CODE_TRANSACTION_ATTEMPTS must be at least 1")]
    TransactionAttempts,
    /// Too few possible codes for the attempts allowed.
    #[error(
        "the code can be guessed: {length} characters from an alphabet of {alphabet} with {attempts} attempts \
         gives worse than 1 in {MINIMUM_SAFETY_FACTOR} odds; set EMAIL_CODE_LENGTH to at least {needed}"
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
}

impl EmailCodeConfig {
    /// Refuses settings under which codes could be guessed or never redeemed. The service
    /// provider runs this at boot, so an application with such settings doesn't start.
    pub fn validate(&self) -> Result<(), InsecureConfig> {
        let alphabet = self.alphabet.as_bytes();

        if !alphabet.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
            return Err(InsecureConfig::AlphabetCharacters);
        }
        if alphabet.iter().enumerate().any(|(i, c)| alphabet[..i].contains(c)) {
            return Err(InsecureConfig::AlphabetRepeats);
        }
        if alphabet.len() < 2 {
            return Err(InsecureConfig::AlphabetTooSmall);
        }
        if !(1..=64).contains(&self.code_length) {
            return Err(InsecureConfig::CodeLength);
        }
        if !(1..=MAXIMUM_TTL).contains(&self.ttl) {
            return Err(InsecureConfig::Ttl);
        }
        if self.max_attempts < 1 {
            return Err(InsecureConfig::Attempts);
        }
        if self.transaction_attempts < 1 {
            return Err(InsecureConfig::TransactionAttempts);
        }

        let required = MINIMUM_SAFETY_FACTOR * u128::from(self.max_attempts);
        let size = alphabet.len() as u128;
        let keyspace = |length: usize| size.checked_pow(u32::try_from(length).unwrap_or(u32::MAX));

        // An overflowing keyspace is larger than any requirement.
        if keyspace(self.code_length).is_some_and(|keyspace| keyspace < required) {
            let needed = (self.code_length..=64)
                .find(|&length| keyspace(length).is_none_or(|keyspace| keyspace >= required))
                .unwrap_or(64);

            return Err(InsecureConfig::Guessable {
                length: self.code_length,
                alphabet: alphabet.len(),
                attempts: self.max_attempts,
                needed,
            });
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn alphabet() -> impl Strategy<Value = String> {
        prop::sample::subsequence(
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789".chars().collect::<Vec<_>>(),
            2..=36,
        )
        .prop_shuffle()
        .prop_map(|characters| characters.into_iter().collect())
    }

    proptest! {
        /// Settings pass exactly when a guesser with every allowed attempt has at most a one in a
        /// million chance, and a refusal names the shortest length that would pass.
        #[test]
        fn settings_pass_exactly_when_codes_cannot_be_guessed(
            alphabet in alphabet(),
            code_length in 1_usize..=20,
            max_attempts in 1_u32..=50,
        ) {
            let config = EmailCodeConfig { alphabet: alphabet.clone(), code_length, max_attempts, ..EmailCodeConfig::default() };
            let required = MINIMUM_SAFETY_FACTOR * u128::from(max_attempts);
            let keyspace = |length: usize| (alphabet.len() as u128).pow(u32::try_from(length).unwrap());

            match config.validate() {
                Ok(()) => prop_assert!(keyspace(code_length) >= required),
                Err(InsecureConfig::Guessable { needed, .. }) => {
                    prop_assert!(keyspace(code_length) < required);
                    prop_assert!(keyspace(needed) >= required);
                    prop_assert!(keyspace(needed - 1) < required);
                    let longer = EmailCodeConfig { code_length: needed, ..config };
                    prop_assert!(longer.validate().is_ok());
                }
                Err(other) => prop_assert!(false, "unexpected refusal: {other}"),
            }
        }

        #[test]
        fn alphabets_with_repeats_or_other_characters_are_refused(alphabet in "[A-Za-z0-9 _-]{2,40}") {
            let bytes = alphabet.as_bytes();
            let clean = bytes.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
            let distinct = bytes.iter().enumerate().all(|(index, c)| !bytes[..index].contains(c));
            let config = EmailCodeConfig { alphabet: alphabet.clone(), code_length: 64, ..EmailCodeConfig::default() };

            match config.validate() {
                Ok(()) => prop_assert!(clean && distinct),
                Err(InsecureConfig::AlphabetCharacters) => prop_assert!(!clean),
                Err(InsecureConfig::AlphabetRepeats) => prop_assert!(clean && !distinct),
                Err(other) => prop_assert!(false, "unexpected refusal: {other}"),
            }
        }
    }

    #[test]
    fn the_defaults_pass_with_room_to_spare() {
        assert_eq!(EmailCodeConfig::default().validate(), Ok(()));
        // 31^6 codes over 5 attempts: about 1 in 177 million.
        assert!(31_u128.pow(6) / 5 > 100 * MINIMUM_SAFETY_FACTOR);
    }

    #[test]
    fn a_keyspace_exactly_at_the_floor_passes() {
        let digits = |max_attempts| EmailCodeConfig {
            alphabet: "0123456789".to_owned(),
            max_attempts,
            ..EmailCodeConfig::default()
        };

        // Six digits are a million codes: enough for one attempt, and not for two.
        assert_eq!(digits(1).validate(), Ok(()));
        assert!(matches!(
            digits(2).validate(),
            Err(InsecureConfig::Guessable { needed: 7, .. })
        ));
    }

    #[test]
    fn a_six_digit_numeric_code_is_refused() {
        let config = EmailCodeConfig {
            alphabet: "0123456789".to_owned(),
            ..EmailCodeConfig::default()
        };

        assert_eq!(
            config.validate(),
            Err(InsecureConfig::Guessable {
                length: 6,
                alphabet: 10,
                attempts: 5,
                needed: 7
            })
        );
    }

    #[test]
    fn settings_that_could_never_work_are_refused() {
        let refusal = |config: EmailCodeConfig| config.validate().unwrap_err();
        let defaults = EmailCodeConfig::default;

        assert_eq!(
            refusal(EmailCodeConfig {
                alphabet: "A".to_owned(),
                ..defaults()
            }),
            InsecureConfig::AlphabetTooSmall
        );
        assert_eq!(
            refusal(EmailCodeConfig {
                code_length: 0,
                ..defaults()
            }),
            InsecureConfig::CodeLength
        );
        assert_eq!(
            refusal(EmailCodeConfig {
                code_length: 65,
                ..defaults()
            }),
            InsecureConfig::CodeLength
        );
        assert_eq!(refusal(EmailCodeConfig { ttl: 0, ..defaults() }), InsecureConfig::Ttl);
        // A day, written out, so the limit can't drift with the constant.
        assert_eq!(
            EmailCodeConfig {
                ttl: 86_400,
                ..defaults()
            }
            .validate(),
            Ok(())
        );
        assert_eq!(
            refusal(EmailCodeConfig {
                ttl: 86_401,
                ..defaults()
            }),
            InsecureConfig::Ttl
        );
        assert_eq!(
            refusal(EmailCodeConfig {
                ttl: MAXIMUM_TTL + 1,
                ..defaults()
            }),
            InsecureConfig::Ttl
        );
        assert_eq!(
            refusal(EmailCodeConfig {
                max_attempts: 0,
                ..defaults()
            }),
            InsecureConfig::Attempts
        );
        assert_eq!(
            refusal(EmailCodeConfig {
                transaction_attempts: 0,
                ..defaults()
            }),
            InsecureConfig::TransactionAttempts
        );
        assert_eq!(
            EmailCodeConfig {
                transaction_attempts: 1,
                ..defaults()
            }
            .validate(),
            Ok(())
        );
    }
}
