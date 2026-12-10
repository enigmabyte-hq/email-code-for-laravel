//! The package's settings, and the check that refuses settings a guesser could beat.

use std::collections::BTreeMap;

use laravel::config::Section;

use crate::identity::Purpose;

/// The characters codes are drawn from by default: capitals and digits without the look-alikes
/// `0`/`O`, `1`/`I`/`L`.
pub const DEFAULT_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// A guesser's odds of hitting a code are never allowed above one in this many, within the attempts
/// one challenge allows and within the wrong codes the limits allow one address in a day. It is a
/// floor, not a setting.
pub const MINIMUM_SAFETY_FACTOR: u128 = 1_000_000;

/// The longest a challenge may stay redeemable, in seconds.
pub const MAXIMUM_TTL: u32 = 86_400;

/// The package's settings, read from the environment. Override any of them in `with_config`, and
/// give one purpose its own with [`purpose`](Self::purpose).
// Each switch is its own environment variable.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, PartialEq, Eq, Section)]
#[non_exhaustive]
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
    /// Wrong codes one address may get per day, across all its challenges. Past it, codes for the
    /// address are refused, right or wrong, and no new ones are sent until the day's allowance
    /// comes back. 0 turns the cap off.
    #[env("EMAIL_CODE_WRONG_CODES_PER_DAY", default = 25)]
    pub wrong_codes_per_day: u32,
    /// How many times a database transaction is run when the database aborts it as the victim of
    /// a deadlock between racing requests. Each run starts over, so nothing is counted twice.
    #[env("EMAIL_CODE_TRANSACTION_ATTEMPTS", default = 5)]
    pub transaction_attempts: u32,
    /// Whether a code or link may be checked inside a database transaction the caller opened. Off,
    /// such a check is refused with an error. On, the check joins the caller's transaction: a
    /// wrong code is counted, and an accepted code or link used up, only if that transaction
    /// commits.
    #[env("EMAIL_CODE_JOIN_TRANSACTIONS", default = false)]
    pub join_transactions: bool,
    /// Whether the scheduler deletes expired challenges every hour.
    #[env("EMAIL_CODE_PRUNE", default = true)]
    pub prune: bool,
    /// What each purpose sets differently, by the purpose's name.
    pub(crate) purposes: BTreeMap<&'static str, PurposeSettings>,
}

/// What one purpose sets differently from the application's settings. Whatever is `None` is the
/// application's.
///
/// Set them once, where the application is configured, and both sending and checking use them
/// for that purpose:
///
/// ```
/// use email_code_for_laravel::{CodeRules, DEFAULT_ALPHABET, EmailCodeConfig, Limits, Purpose};
///
/// const DELETING: Purpose = Purpose::from_static("delete-account");
/// const LONGER: CodeRules<'static> = CodeRules {
///     alphabet: DEFAULT_ALPHABET,
///     code_length: 8,
///     max_attempts: 3,
/// }
/// .checked();
/// const SHORTER: Limits = Limits { ttl: 300, ..Limits::DEFAULT }.checked();
///
/// let mut settings = EmailCodeConfig::default();
/// let deleting = settings.purpose(DELETING);
/// deleting.rules = Some(LONGER);
/// deleting.limits = Some(SHORTER);
///
/// assert_eq!(settings.for_purpose(&DELETING).code_length, 8);
/// assert_eq!(settings.for_purpose(&DELETING).ttl, 300);
/// assert_eq!(settings.for_purpose(&Purpose::sign_in()).code_length, 6);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PurposeSettings {
    /// The alphabet, code length and attempts.
    pub rules: Option<CodeRules<'static>>,
    /// The time to live, send limits and wrong-code limit.
    pub limits: Option<Limits>,
    /// Whether each challenge also carries a magic-link token.
    pub links: Option<bool>,
    /// Whether the code and the link each work once.
    pub each_secret_once: Option<bool>,
}

/// Why the settings were refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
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
    /// Neither the hourly send limit nor the daily wrong-code limit is on.
    #[error("EMAIL_CODE_SENDS_PER_HOUR and EMAIL_CODE_WRONG_CODES_PER_DAY can't both be 0")]
    Unlimited,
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
    /// Too few possible codes for the wrong codes the limits allow one address in a day.
    #[error(
        "the code can be guessed: the limits allow one address about {guesses} wrong codes a day, and {length} \
         characters from an alphabet of {alphabet} gives worse than 1 in {MINIMUM_SAFETY_FACTOR} odds over them; \
         set EMAIL_CODE_LENGTH to at least {needed}, or lower EMAIL_CODE_WRONG_CODES_PER_DAY or \
         EMAIL_CODE_SENDS_PER_HOUR"
    )]
    GuessableInADay {
        /// Configured code length.
        length: usize,
        /// Configured alphabet size.
        alphabet: usize,
        /// About how many wrong codes the limits allow one address in a day.
        guesses: u128,
        /// The shortest code length that would pass with this alphabet and these limits.
        needed: usize,
    },
}

/// The settings that decide how hard a code is to guess, in a form that can be a constant, so a
/// weak combination can fail the build instead of the boot:
///
/// ```
/// use email_code_for_laravel::CodeRules;
///
/// const RULES: CodeRules<'static> = CodeRules {
///     alphabet: "0123456789",
///     code_length: 8,
///     max_attempts: 3,
/// }
/// .checked();
/// ```
///
/// Six digits there would not compile:
///
/// ```compile_fail
/// use email_code_for_laravel::CodeRules;
///
/// const RULES: CodeRules<'static> = CodeRules {
///     alphabet: "0123456789",
///     code_length: 6,
///     max_attempts: 3,
/// }
/// .checked();
/// ```
///
/// Put them into the settings with [`EmailCodeConfig::with_rules`]. Settings that come from the
/// environment can only be checked at boot, and still are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeRules<'a> {
    /// The characters codes are drawn from: distinct ASCII capitals and digits.
    pub alphabet: &'a str,
    /// Characters in a code.
    pub code_length: usize,
    /// Wrong codes allowed before a challenge is burned.
    pub max_attempts: u32,
}

impl CodeRules<'static> {
    /// The rules the package uses when nothing is set, checked when the crate is compiled.
    pub const DEFAULT: Self = Self {
        alphabet: DEFAULT_ALPHABET,
        code_length: 6,
        max_attempts: 5,
    }
    .checked();
}

impl CodeRules<'_> {
    /// Refuses rules under which a code could be guessed or never redeemed.
    pub const fn check(&self) -> Result<(), InsecureConfig> {
        let alphabet = self.alphabet.as_bytes();

        let mut index = 0;
        while index < alphabet.len() {
            if !(alphabet[index].is_ascii_uppercase() || alphabet[index].is_ascii_digit()) {
                return Err(InsecureConfig::AlphabetCharacters);
            }
            index += 1;
        }

        let mut index = 1;
        while index < alphabet.len() {
            let mut earlier = 0;
            while earlier < index {
                if alphabet[earlier] == alphabet[index] {
                    return Err(InsecureConfig::AlphabetRepeats);
                }
                earlier += 1;
            }
            index += 1;
        }

        if alphabet.len() < 2 {
            return Err(InsecureConfig::AlphabetTooSmall);
        }
        if self.code_length < 1 || self.code_length > 64 {
            return Err(InsecureConfig::CodeLength);
        }
        if self.max_attempts < 1 {
            return Err(InsecureConfig::Attempts);
        }

        if self.guessable(self.code_length) {
            return Err(InsecureConfig::Guessable {
                length: self.code_length,
                alphabet: alphabet.len(),
                attempts: self.max_attempts,
                needed: self.shortest_with(self.code_length, self.codes_for_a_challenge()),
            });
        }

        Ok(())
    }

    /// The same rules, or a panic naming what is wrong with them. In a `const` that panic is a
    /// compile error.
    #[must_use]
    pub const fn checked(self) -> Self {
        match self.check() {
            Ok(()) => self,
            Err(InsecureConfig::AlphabetCharacters) => panic!("the alphabet may hold only ASCII capitals and digits"),
            Err(InsecureConfig::AlphabetRepeats) => panic!("the alphabet repeats a character"),
            Err(InsecureConfig::AlphabetTooSmall) => panic!("the alphabet needs at least 2 characters"),
            Err(InsecureConfig::CodeLength) => panic!("the code length must be between 1 and 64"),
            Err(InsecureConfig::Attempts) => panic!("at least 1 attempt must be allowed"),
            Err(_) => panic!(
                "the code can be guessed: a guesser must have no better than 1 chance in 1,000,000 across the \
                 attempts allowed; lengthen the code, widen the alphabet or allow fewer attempts"
            ),
        }
    }

    /// The shortest length from `length` up with at least `required` codes. Two characters and
    /// 128 places are more codes than a `u128` counts, so this ends by 128.
    const fn shortest_with(&self, length: usize, required: u128) -> usize {
        if self.fewer_codes_than(length, required) {
            self.shortest_with(length + 1, required)
        } else {
            length
        }
    }

    /// The codes one challenge's attempts need for a guesser's odds to stay at the floor.
    const fn codes_for_a_challenge(&self) -> u128 {
        MINIMUM_SAFETY_FACTOR * self.max_attempts as u128
    }

    /// Whether codes of this length leave a guesser better odds than the floor.
    const fn guessable(&self, length: usize) -> bool {
        self.fewer_codes_than(length, self.codes_for_a_challenge())
    }

    /// Whether there are fewer than `required` codes of this length. A keyspace too large for a
    /// `u128` is larger than any requirement.
    const fn fewer_codes_than(&self, length: usize, required: u128) -> bool {
        // The length is at most 128 here.
        #[allow(clippy::cast_possible_truncation)]
        match (self.alphabet.len() as u128).checked_pow(length as u32) {
            Some(keyspace) => keyspace < required,
            None => false,
        }
    }
}

/// The settings that bound how long a challenge lasts and how often an address is emailed or may
/// get a code wrong, in a form that can be a constant, so limits that would be refused at boot
/// fail the build instead:
///
/// ```
/// use email_code_for_laravel::Limits;
///
/// const LIMITS: Limits = Limits {
///     ttl: 300,
///     wrong_codes_per_day: 10,
///     ..Limits::DEFAULT
/// }
/// .checked();
/// ```
///
/// Turning off both the hourly send limit and the daily wrong-code limit would not compile:
///
/// ```compile_fail
/// use email_code_for_laravel::Limits;
///
/// const LIMITS: Limits = Limits {
///     sends_per_hour: 0,
///     wrong_codes_per_day: 0,
///     ..Limits::DEFAULT
/// }
/// .checked();
/// ```
///
/// Nor would a challenge that lasts longer than a day:
///
/// ```compile_fail
/// use email_code_for_laravel::Limits;
///
/// const LIMITS: Limits = Limits {
///     ttl: 86_401,
///     ..Limits::DEFAULT
/// }
/// .checked();
/// ```
///
/// Put them into the settings with [`EmailCodeConfig::with_limits`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Seconds a code or link stays redeemable.
    pub ttl: u32,
    /// Seconds one address waits between two emails. 0 turns the wait off.
    pub send_cooldown: u32,
    /// Emails one address may be sent per hour. 0 turns the cap off.
    pub sends_per_hour: u32,
    /// Wrong codes one address may get per day, across all its challenges. 0 turns the cap off.
    pub wrong_codes_per_day: u32,
}

impl Limits {
    /// The limits the package uses when nothing is set, checked when the crate is compiled.
    pub const DEFAULT: Self = Self {
        ttl: 900,
        send_cooldown: 30,
        sends_per_hour: 5,
        wrong_codes_per_day: 25,
    }
    .checked();

    /// Refuses a time to live of zero or over a day, and limits with both the hourly send limit
    /// and the daily wrong-code limit off.
    pub const fn check(&self) -> Result<(), InsecureConfig> {
        if self.ttl < 1 || self.ttl > MAXIMUM_TTL {
            return Err(InsecureConfig::Ttl);
        }
        if self.sends_per_hour == 0 && self.wrong_codes_per_day == 0 {
            return Err(InsecureConfig::Unlimited);
        }

        Ok(())
    }

    /// The same limits, or a panic naming what is wrong with them. In a `const` that panic is a
    /// compile error.
    #[must_use]
    pub const fn checked(self) -> Self {
        match self.check() {
            Ok(()) => self,
            Err(InsecureConfig::Ttl) => panic!("the time to live must be between 1 second and a day"),
            Err(_) => panic!("the hourly send limit and the daily wrong-code limit can't both be 0"),
        }
    }
}

impl EmailCodeConfig {
    /// These settings with the time to live, send limits and wrong-code limit taken from `limits`.
    #[must_use]
    pub fn with_limits(self, limits: Limits) -> Self {
        Self {
            ttl: limits.ttl,
            send_cooldown: limits.send_cooldown,
            sends_per_hour: limits.sends_per_hour,
            wrong_codes_per_day: limits.wrong_codes_per_day,
            ..self
        }
    }

    /// The part of these settings that bounds time, emails and wrong codes.
    #[must_use]
    pub fn limits(&self) -> Limits {
        Limits {
            ttl: self.ttl,
            send_cooldown: self.send_cooldown,
            sends_per_hour: self.sends_per_hour,
            wrong_codes_per_day: self.wrong_codes_per_day,
        }
    }

    /// What `purpose` sets differently, to read or to change. In `with_config`:
    ///
    /// ```
    /// use email_code_for_laravel::{EmailCodeConfig, Limits, Purpose};
    ///
    /// const DELETING: Purpose = Purpose::from_static("delete-account");
    ///
    /// fn configure(settings: &mut EmailCodeConfig) {
    ///     settings.purpose(DELETING).limits = Some(Limits { ttl: 300, ..Limits::DEFAULT });
    /// }
    /// ```
    pub fn purpose(&mut self, purpose: Purpose) -> &mut PurposeSettings {
        self.purposes.entry(purpose.as_str()).or_default()
    }

    /// The settings in force for `purpose`: these, with what the purpose sets differently.
    #[must_use]
    pub fn for_purpose(&self, purpose: &Purpose) -> Self {
        let mut settings = self.clone();
        let own = settings.purposes.remove(purpose.as_str());
        // The result is one purpose's settings, so it carries no purposes of its own.
        settings.purposes.clear();
        let Some(own) = own else {
            return settings;
        };

        if let Some(rules) = own.rules {
            settings = settings.with_rules(rules);
        }
        if let Some(limits) = own.limits {
            settings = settings.with_limits(limits);
        }
        settings.links = own.links.unwrap_or(settings.links);
        settings.each_secret_once = own.each_secret_once.unwrap_or(settings.each_secret_once);

        settings
    }

    /// These settings with the alphabet, code length and attempts taken from `rules`.
    #[must_use]
    pub fn with_rules(self, rules: CodeRules<'_>) -> Self {
        Self {
            alphabet: rules.alphabet.to_owned(),
            code_length: rules.code_length,
            max_attempts: rules.max_attempts,
            ..self
        }
    }

    /// The part of these settings that decides how hard a code is to guess.
    #[must_use]
    pub fn rules(&self) -> CodeRules<'_> {
        CodeRules {
            alphabet: &self.alphabet,
            code_length: self.code_length,
            max_attempts: self.max_attempts,
        }
    }

    /// Refuses settings under which codes could be guessed or never redeemed, for the application
    /// or for any purpose with settings of its own. The number of possible codes must be at least
    /// [`MINIMUM_SAFETY_FACTOR`] times the attempts one challenge allows, and the same times the
    /// wrong codes the limits allow one address in a day. The service provider runs this at boot, so an
    /// application with such settings doesn't start.
    pub fn validate(&self) -> Result<(), InsecureConfig> {
        self.check()?;
        for name in self.purposes.keys() {
            self.for_purpose(&Purpose::from_static(name)).check()?;
        }

        if self.transaction_attempts < 1 {
            return Err(InsecureConfig::TransactionAttempts);
        }

        Ok(())
    }
}

impl EmailCodeConfig {
    /// Checks the settings one purpose is sent and checked under: the rules, the limits, and the
    /// two together.
    fn check(&self) -> Result<(), InsecureConfig> {
        let rules = self.rules();
        rules.check()?;
        self.limits().check()?;

        let guesses = self.wrong_codes_a_day();
        let required = MINIMUM_SAFETY_FACTOR * guesses;
        if rules.fewer_codes_than(self.code_length, required) {
            return Err(InsecureConfig::GuessableInADay {
                length: self.code_length,
                alphabet: self.alphabet.len(),
                guesses,
                needed: rules.shortest_with(self.code_length, required),
            });
        }

        Ok(())
    }

    /// About how many wrong codes one address can get in a day: the daily allowance, or what the
    /// hourly send limit lets through when that is lower or the allowance is off.
    fn wrong_codes_a_day(&self) -> u128 {
        let by_sends = 24 * u128::from(self.sends_per_hour) * u128::from(self.max_attempts);

        match (self.wrong_codes_per_day, self.sends_per_hour) {
            (0, _) => by_sends,
            (daily, 0) => daily.into(),
            (daily, _) => by_sends.min(daily.into()),
        }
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
        /// Settings pass exactly when a guesser has at most a one in a million chance, both with
        /// every attempt one challenge allows and with every wrong code the limits allow one
        /// address in a day. A refusal names the shortest length that would pass.
        #[test]
        fn settings_pass_exactly_when_codes_cannot_be_guessed(
            alphabet in alphabet(),
            code_length in 1_usize..=20,
            max_attempts in 1_u32..=50,
            sends_per_hour in prop_oneof![Just(0_u32), 1_u32..=40, any::<u32>()],
            wrong_codes_per_day in prop_oneof![Just(0_u32), 1_u32..=400, any::<u32>()],
        ) {
            prop_assume!(sends_per_hour > 0 || wrong_codes_per_day > 0);
            let config = EmailCodeConfig {
                alphabet: alphabet.clone(),
                code_length,
                max_attempts,
                sends_per_hour,
                wrong_codes_per_day,
                ..EmailCodeConfig::default()
            };
            // What the hourly send limit lets through in a day, when it is on.
            let by_sends = 24 * u128::from(sends_per_hour) * u128::from(max_attempts);
            let a_day = match (wrong_codes_per_day, sends_per_hour) {
                (0, _) => by_sends,
                (daily, 0) => u128::from(daily),
                (daily, _) => u128::from(daily).min(by_sends),
            };
            let for_a_challenge = MINIMUM_SAFETY_FACTOR * u128::from(max_attempts);
            let for_a_day = MINIMUM_SAFETY_FACTOR * a_day;
            let keyspace = |length: usize| (alphabet.len() as u128).checked_pow(u32::try_from(length).unwrap()).unwrap_or(u128::MAX);

            match config.validate() {
                Ok(()) => prop_assert!(keyspace(code_length) >= for_a_challenge.max(for_a_day)),
                Err(InsecureConfig::Guessable { needed, .. }) => {
                    prop_assert!(keyspace(code_length) < for_a_challenge);
                    prop_assert!(keyspace(needed) >= for_a_challenge);
                    prop_assert!(keyspace(needed - 1) < for_a_challenge);
                }
                Err(InsecureConfig::GuessableInADay { length, alphabet: size, guesses, needed }) => {
                    prop_assert_eq!((length, size, guesses), (code_length, alphabet.len(), a_day));
                    prop_assert!(keyspace(code_length) >= for_a_challenge);
                    prop_assert!(keyspace(code_length) < for_a_day);
                    prop_assert!(keyspace(needed) >= for_a_day);
                    prop_assert!(keyspace(needed - 1) < for_a_day);
                    if needed <= 64 {
                        let longer = EmailCodeConfig { code_length: needed, ..config };
                        prop_assert_eq!(longer.validate(), Ok(()));
                    }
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

    proptest! {
        /// Limits pass exactly when the time to live is 1 second to a day and at least one of
        /// the hourly send limit and the daily wrong-code limit is on. Settings that take them
        /// fail the same way, and give them back unchanged.
        #[test]
        fn limits_pass_exactly_when_they_bound_time_and_guesses(
            ttl in prop_oneof![0_u32..=3, 86_398_u32..=86_402, any::<u32>()],
            send_cooldown in prop_oneof![Just(0_u32), any::<u32>()],
            sends_per_hour in prop_oneof![2 => Just(0_u32), 1 => any::<u32>()],
            wrong_codes_per_day in prop_oneof![2 => Just(0_u32), 1 => any::<u32>()],
        ) {
            let limits = Limits { ttl, send_cooldown, sends_per_hour, wrong_codes_per_day };
            let expected = if ttl == 0 || ttl > 86_400 {
                Err(InsecureConfig::Ttl)
            } else if sends_per_hour == 0 && wrong_codes_per_day == 0 {
                Err(InsecureConfig::Unlimited)
            } else {
                Ok(())
            };
            let config = EmailCodeConfig::default().with_limits(limits);

            prop_assert_eq!(limits.check(), expected.clone());
            // Limits that pass alone may still allow more wrong codes a day than six characters bear.
            match config.validate() {
                Err(InsecureConfig::GuessableInADay { .. }) => prop_assert_eq!(expected.clone(), Ok(())),
                settings => prop_assert_eq!(settings, expected.clone()),
            }
            prop_assert_eq!(config.limits(), limits);
            prop_assert_eq!(std::panic::catch_unwind(|| limits.checked()).is_ok(), expected.is_ok());
        }
    }

    proptest! {
        /// A purpose gets the application's settings with exactly what it sets differently, other
        /// purposes get the application's, and settings are refused when any purpose's would be.
        #[test]
        fn a_purpose_overrides_only_what_it_sets(
            rules in prop::option::of((6_usize..=10, 1_u32..=40)),
            limits in prop::option::of((prop_oneof![0_u32..=2, 60_u32..=600], 0_u32..=3, 0_u32..=3)),
            links in prop::option::of(any::<bool>()),
            each_secret_once in prop::option::of(any::<bool>()),
        ) {
            const DELETING: Purpose = Purpose::from_static("delete-account");
            let rules = rules.map(|(code_length, max_attempts)| CodeRules { alphabet: "0123456789", code_length, max_attempts });
            let limits = limits.map(|(ttl, sends_per_hour, wrong_codes_per_day)| Limits { ttl, send_cooldown: 7, sends_per_hour, wrong_codes_per_day });
            let base = EmailCodeConfig::default();
            let mut config = base.clone();
            let own = config.purpose(DELETING);
            own.rules = rules;
            own.limits = limits;
            own.links = links;
            own.each_secret_once = each_secret_once;

            let deleting = config.for_purpose(&DELETING);
            prop_assert_eq!(deleting.rules(), rules.unwrap_or(base.rules()));
            prop_assert_eq!(deleting.limits(), limits.unwrap_or(base.limits()));
            prop_assert_eq!(deleting.links, links.unwrap_or(base.links));
            prop_assert_eq!(deleting.each_secret_once, each_secret_once.unwrap_or(base.each_secret_once));
            prop_assert_eq!(config.for_purpose(&Purpose::sign_in()), base.clone());
            prop_assert_eq!(base.for_purpose(&DELETING), base.clone());

            // Settings with this purpose's own in place of the application's pass or fail alike.
            let alone = base.clone().with_rules(deleting.rules()).with_limits(deleting.limits());
            prop_assert_eq!(config.validate(), alone.validate());
            if rules.is_some_and(|rules| rules.check().is_err()) || limits.is_some_and(|limits| limits.check().is_err()) {
                prop_assert!(config.validate().is_err());
            }
        }
    }

    #[test]
    fn the_default_limits_are_the_ones_the_environment_defaults_to() {
        assert_eq!(EmailCodeConfig::default().limits(), Limits::DEFAULT);
        assert_eq!(
            EmailCodeConfig::default().with_limits(Limits::DEFAULT),
            EmailCodeConfig::default()
        );
    }

    #[test]
    fn the_defaults_pass_with_room_to_spare() {
        assert_eq!(EmailCodeConfig::default().validate(), Ok(()));
        // The rules checked at compile time are the ones the environment defaults to.
        assert_eq!(EmailCodeConfig::default().rules(), CodeRules::DEFAULT);
        assert_eq!(
            EmailCodeConfig::default().with_rules(CodeRules::DEFAULT),
            EmailCodeConfig::default()
        );
        // 31^6 codes over 5 attempts: about 1 in 177 million.
        assert!(31_u128.pow(6) / 5 > 100 * MINIMUM_SAFETY_FACTOR);
    }

    #[test]
    fn guessing_must_be_limited_by_sends_or_by_wrong_codes() {
        let limits = |sends_per_hour, wrong_codes_per_day| {
            EmailCodeConfig {
                sends_per_hour,
                wrong_codes_per_day,
                ..EmailCodeConfig::default()
            }
            .validate()
        };

        assert_eq!(limits(0, 0), Err(InsecureConfig::Unlimited));
        assert_eq!(limits(1, 0), Ok(()));
        assert_eq!(limits(0, 1), Ok(()));
    }

    #[test]
    fn the_wrong_codes_allowed_in_a_day_need_enough_codes() {
        let digits = |code_length, sends_per_hour, wrong_codes_per_day| EmailCodeConfig {
            alphabet: "0123456789".to_owned(),
            code_length,
            max_attempts: 2,
            sends_per_hour,
            wrong_codes_per_day,
            ..EmailCodeConfig::default()
        };
        let refused = |guesses, needed| {
            Err(InsecureConfig::GuessableInADay {
                length: 8,
                alphabet: 10,
                guesses,
                needed,
            })
        };

        // A hundred million codes are enough for 100 wrong codes a day, and not for 101.
        assert_eq!(digits(8, 0, 100).validate(), Ok(()));
        assert_eq!(digits(8, 0, 101).validate(), refused(101, 9));
        assert_eq!(digits(9, 0, 101).validate(), Ok(()));
        // With the daily limit off, the hourly send limit decides: 2 sends of 2 attempts, 24 times.
        assert_eq!(digits(8, 2, 0).validate(), Ok(()));
        assert_eq!(digits(8, 3, 0).validate(), refused(144, 9));
        // With both on, the lower of the two counts.
        assert_eq!(digits(8, 2, 5_000).validate(), Ok(()));
        assert_eq!(digits(8, 3, 100).validate(), Ok(()));
        assert_eq!(digits(8, 3, 5_000).validate(), refused(144, 9));
    }

    #[test]
    fn the_defaults_pass_with_the_daily_limit_off_and_a_high_send_limit_does_not() {
        let sends = |sends_per_hour| EmailCodeConfig {
            sends_per_hour,
            wrong_codes_per_day: 0,
            ..EmailCodeConfig::default()
        };

        // 5 sends an hour of 5 attempts each: 600 wrong codes a day against 31^6 codes.
        assert_eq!(sends(5).validate(), Ok(()));
        assert_eq!(
            sends(100_000).validate(),
            Err(InsecureConfig::GuessableInADay {
                length: 6,
                alphabet: 31,
                guesses: 12_000_000,
                needed: 9
            })
        );
    }

    #[test]
    fn a_keyspace_exactly_at_the_floor_passes() {
        let digits = |max_attempts| EmailCodeConfig {
            alphabet: "0123456789".to_owned(),
            max_attempts,
            wrong_codes_per_day: 1,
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
    fn rules_set_in_code_replace_the_three_settings_they_cover() {
        const RULES: CodeRules<'static> = CodeRules {
            alphabet: "0123456789",
            code_length: 8,
            max_attempts: 3,
        }
        .checked();

        let config = EmailCodeConfig::default().with_rules(RULES);

        assert_eq!(config.rules(), RULES);
        assert_eq!(config.validate(), Ok(()));
        assert_eq!(
            EmailCodeConfig {
                alphabet: "0123456789".to_owned(),
                code_length: 8,
                max_attempts: 3,
                ..config.clone()
            },
            config
        );
    }

    #[test]
    #[should_panic(expected = "the code can be guessed")]
    fn checking_weak_rules_outside_a_constant_panics() {
        let _ = CodeRules {
            alphabet: "0123456789",
            code_length: 6,
            max_attempts: 5,
        }
        .checked();
    }

    #[test]
    fn a_repeated_character_is_refused_wherever_it_sits() {
        for alphabet in ["AAB", "ABA", "BAA", "ABCDEFGHJKMNPQRSTUVWXYZ2345678A"] {
            let rules = CodeRules {
                alphabet,
                ..CodeRules::DEFAULT
            };

            assert_eq!(rules.check(), Err(InsecureConfig::AlphabetRepeats), "{alphabet}");
        }
    }

    #[test]
    fn the_smallest_alphabet_and_most_attempts_still_pass_at_the_longest_code() {
        let rules = CodeRules {
            alphabet: "AB",
            code_length: 1,
            max_attempts: u32::MAX,
        };

        assert_eq!(
            rules.check(),
            Err(InsecureConfig::Guessable {
                length: 1,
                alphabet: 2,
                attempts: u32::MAX,
                needed: 52
            })
        );
        assert_eq!(
            CodeRules {
                code_length: 64,
                ..rules
            }
            .check(),
            Ok(())
        );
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
