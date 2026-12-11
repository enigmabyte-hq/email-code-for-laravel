//! Making codes and link tokens, and the keyed hashes that are all the database ever holds of them.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use serde::{Serialize, Serializer};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::config::EmailCodeConfig;
use crate::identity::{Email, Purpose};

const KEY_CONTEXT: &str = "email-code-for-laravel/v1/hash-key";
/// 43 characters from 62 are just over 256 bits.
const LINK_TOKEN_LENGTH: usize = 43;

/// A one-time code as the person reads and types it. Its `Debug` output hides the value.
///
/// A code can be written out but never read back in: it implements `Serialize` so that it can be
/// a field of a mailable and shown by the email's view, and leaves out `Deserialize` on purpose.
/// A queued job has to be read back by the worker, so a job that holds a code doesn't compile:
///
/// ```compile_fail,E0599
/// use email_code_for_laravel::Code;
/// use laravel::queue::{Queueable, job};
///
/// #[derive(Queueable)]
/// pub struct SendSignInCode {
///     pub email: String,
///     pub code: Code,
/// }
///
/// #[job]
/// impl SendSignInCode {
///     async fn handle(self) -> laravel::Result<()> {
///         Ok(())
///     }
/// }
/// ```
///
/// The same job compiles once the code is gone, so the code is what the compiler refuses:
///
/// ```
/// use laravel::queue::{Queueable, job};
///
/// #[derive(Queueable)]
/// pub struct SendSignInCode {
///     pub email: String,
/// }
///
/// #[job]
/// impl SendSignInCode {
///     async fn handle(self) -> laravel::Result<()> {
///         Ok(())
///     }
/// }
/// ```
///
/// Queue the email itself instead (`mail::to(..).queue(..)`). Laravel renders it first and keeps
/// the rendered email encrypted until a worker sends it. A mailable may hold a code:
///
/// ```
/// use email_code_for_laravel::Code;
/// use laravel::mail::Mailable;
///
/// #[derive(Mailable)]
/// pub struct SignInCode {
///     pub code: Code,
/// }
/// ```
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct Code(String);

/// A magic-link token: 43 random letters and digits, just over 256 bits. Its `Debug` output hides
/// the value.
///
/// Like [`Code`], it can be written out for an email's view but not read back in, so it can't be
/// a field of a queued job:
///
/// ```compile_fail,E0599
/// use email_code_for_laravel::LinkToken;
/// use laravel::queue::{Queueable, job};
///
/// #[derive(Queueable)]
/// pub struct SendSignInLink {
///     pub email: String,
///     pub link: LinkToken,
/// }
///
/// #[job]
/// impl SendSignInLink {
///     async fn handle(self) -> laravel::Result<()> {
///         Ok(())
///     }
/// }
/// ```
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct LinkToken(String);

macro_rules! secret_text {
    ($name:ident) => {
        impl $name {
            /// The secret itself, to put in the email. Don't log it.
            #[must_use]
            pub fn expose(&self) -> &str {
                &self.0
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(redacted)"))
            }
        }
    };
}

secret_text!(Code);
secret_text!(LinkToken);

/// Random letters and digits from the framework, which draws them from the operating system.
fn random(length: usize) -> Zeroizing<String> {
    Zeroizing::new(laravel::str::random(length))
}

impl Code {
    /// Draws a code from the configured alphabet, every code equally likely.
    pub(crate) fn generate(config: &EmailCodeConfig) -> Self {
        let mut code = String::with_capacity(config.code_length);

        // The framework's random strings are uniform over letters and digits. Keeping only the
        // characters of the alphabet, as drawn, leaves each of them equally likely.
        // A working random source fills any allowed code long before this many draws. One that
        // doesn't is broken, and failing the request is better than spinning or a weak code.
        for _ in 0..1_000 {
            if code.len() == config.code_length {
                return Self(code);
            }

            let missing = config.code_length - code.len();
            code.extend(
                random(64)
                    .chars()
                    .filter(|&c| config.alphabet.contains(c))
                    .take(missing),
            );
        }

        panic!("the random source gave no characters a code can use");
    }

    /// What a person typed, as the code it would be: spaces and hyphens dropped, letters
    /// capitalised. Returns `None` when it couldn't be a code under these settings.
    pub(crate) fn from_input(input: &str, config: &EmailCodeConfig) -> Option<Self> {
        let code: String = input
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect();

        let fits = code.len() == config.code_length && code.bytes().all(|c| config.alphabet.as_bytes().contains(&c));

        fits.then_some(Self(code))
    }
}

impl LinkToken {
    pub(crate) fn generate() -> Self {
        Self(random(LINK_TOKEN_LENGTH).to_string())
    }

    /// A token as it arrived in a request. Returns `None` when it isn't shaped like one.
    pub(crate) fn from_input(input: &str) -> Option<Self> {
        let shaped = input.len() == LINK_TOKEN_LENGTH && input.bytes().all(|c| c.is_ascii_alphanumeric());

        shaped.then(|| Self(input.to_owned()))
    }
}

/// Hashes codes and link tokens with HMAC-SHA-256 under a key derived from the application's key,
/// so a copy of the database alone can neither reveal a secret nor confirm a guess.
#[derive(Clone)]
pub(crate) struct Hasher {
    key: Zeroizing<[u8; 32]>,
}

impl fmt::Debug for Hasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hasher(redacted)")
    }
}

impl Hasher {
    /// Derives the hashing key from the application's key. The application key itself is never
    /// used to hash, so these hashes say nothing about anything else it protects.
    pub(crate) fn new(application_key: &[u8]) -> Self {
        let mut mac = Hmac::<Sha256>::new_from_slice(application_key).expect("HMAC accepts keys of any length");
        mac.update(KEY_CONTEXT.as_bytes());

        Self {
            key: Zeroizing::new(mac.finalize().into_bytes().into()),
        }
    }

    /// The hash of a code for one address and purpose. The same code for another address or
    /// purpose hashes differently, so a code can't be redeemed where it wasn't sent.
    pub(crate) fn code(&self, email: &Email, purpose: &Purpose, code: &Code) -> String {
        self.digest("code", &[email.as_str(), purpose.as_str(), code.expose()])
    }

    /// Whether `stored` is the hash of this code for this address and purpose, in constant time.
    pub(crate) fn code_matches(&self, email: &Email, purpose: &Purpose, code: &Code, stored: &str) -> bool {
        self.code(email, purpose, code)
            .as_bytes()
            .ct_eq(stored.as_bytes())
            .into()
    }

    /// The hash of a link token for one purpose. The same token hashes differently for another
    /// purpose, so a link is only found where it was sent for.
    pub(crate) fn link(&self, purpose: &Purpose, token: &LinkToken) -> String {
        self.digest("link", &[purpose.as_str(), token.expose()])
    }

    /// A name for an address and purpose that doesn't show either, for rate limiter keys.
    pub(crate) fn recipient(&self, email: &Email, purpose: &Purpose) -> String {
        self.digest("recipient", &[email.as_str(), purpose.as_str()])
    }

    /// HMAC-SHA-256 of the parts, as lowercase hex.
    fn digest(&self, kind: &str, parts: &[&str]) -> String {
        const DIGITS: &[u8; 16] = b"0123456789abcdef";

        let mut mac = Hmac::<Sha256>::new_from_slice(&*self.key).expect("HMAC accepts keys of any length");
        mac.update(kind.as_bytes());
        // Each part is preceded by its length, so no two lists of parts make the same message.
        for part in parts {
            mac.update(&(part.len() as u64).to_be_bytes());
            mac.update(part.as_bytes());
        }

        mac.finalize()
            .into_bytes()
            .iter()
            .flat_map(|byte| [DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 15)]])
            .map(char::from)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// A key drawn once per test run. No key is written into the source, test or not.
    fn random_key() -> Zeroizing<String> {
        random(32)
    }

    fn hasher() -> Hasher {
        static KEY: std::sync::LazyLock<Zeroizing<String>> = std::sync::LazyLock::new(random_key);

        Hasher::new(KEY.as_bytes())
    }

    /// Compiles only while a code and a link can be fields of a mailable, as the README shows.
    #[derive(laravel::mail::Mailable)]
    #[allow(dead_code)]
    struct SignInCode {
        code: Code,
        link: Option<LinkToken>,
    }

    proptest! {
        /// A view is given exactly the text `expose` returns, whatever the settings.
        #[test]
        fn a_code_and_a_link_are_written_out_as_their_text(length in 6_usize..=32) {
            let config = EmailCodeConfig { code_length: length, ..EmailCodeConfig::default() };
            let code = Code::generate(&config);
            let link = LinkToken::generate();

            prop_assert_eq!(serde_json::to_value(&code).unwrap(), serde_json::Value::from(code.expose()));
            prop_assert_eq!(serde_json::to_value(&link).unwrap(), serde_json::Value::from(link.expose()));
        }

        #[test]
        fn generated_codes_follow_the_settings(length in 6_usize..=32) {
            let config = EmailCodeConfig { code_length: length, ..EmailCodeConfig::default() };
            let code = Code::generate(&config);

            prop_assert_eq!(code.expose().len(), length);
            prop_assert!(code.expose().bytes().all(|c| config.alphabet.as_bytes().contains(&c)));
            prop_assert_eq!(Code::from_input(code.expose(), &config), Some(code));
        }

        /// However a person spaces, hyphenates or cases the code, it reads as the same code.
        #[test]
        fn typed_codes_ignore_spacing_and_case(
            breaks in prop::collection::vec(prop::sample::select(vec!["", " ", "-", "\t", " - "]), 7),
            lower in any::<bool>(),
        ) {
            let config = EmailCodeConfig::default();
            let code = Code::generate(&config);
            let mut typed = String::new();
            for (index, character) in code.expose().chars().enumerate() {
                typed.push_str(breaks[index]);
                typed.push(if lower { character.to_ascii_lowercase() } else { character });
            }
            typed.push_str(breaks[6]);

            prop_assert_eq!(Code::from_input(&typed, &config), Some(code));
        }

        #[test]
        fn input_that_is_not_a_code_is_refused(input in "\\PC{0,12}") {
            let config = EmailCodeConfig::default();
            let cleaned: String = input.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
            let is_code = cleaned.len() == 6
                && cleaned.chars().all(|c| c.is_ascii() && config.alphabet.contains(c.to_ascii_uppercase()));

            prop_assert_eq!(Code::from_input(&input, &config).is_some(), is_code);
        }

        /// A code hashes differently for every address and purpose, so it can't be redeemed
        /// anywhere but where it was sent.
        #[test]
        fn code_hashes_are_bound_to_the_address_and_purpose(
            a in "[a-z]{1,8}@[a-z]{1,8}\\.test",
            b in "[a-z]{1,8}@[a-z]{1,8}\\.test",
            purpose_a in "[a-z-]{1,8}",
            purpose_b in "[a-z-]{1,8}",
        ) {
            let code = Code::generate(&EmailCodeConfig::default());
            let (a, b) = (Email::parse(&a).unwrap(), Email::parse(&b).unwrap());
            let fixed = |name: String| Purpose::from_static(Box::leak(name.into_boxed_str()));
            let (purpose_a, purpose_b) = (fixed(purpose_a), fixed(purpose_b));
            let same = a == b && purpose_a == purpose_b;
            let stored = hasher().code(&a, &purpose_a, &code);

            prop_assert!(hasher().code_matches(&a, &purpose_a, &code, &stored));
            prop_assert_eq!(hasher().code_matches(&b, &purpose_b, &code, &stored), same);
            prop_assert_eq!(hasher().recipient(&a, &purpose_a) == hasher().recipient(&b, &purpose_b), same);
        }

        /// A link token hashes differently for every purpose, so the hash a link is looked up by
        /// is only ever the one of the purpose it was sent for.
        #[test]
        fn link_hashes_are_bound_to_the_purpose(
            purpose_a in "[a-z]{1,4}[_-]?[a-z]{0,4}",
            purpose_b in "[a-z]{1,4}[_-]?[a-z]{0,4}",
        ) {
            let fixed = |name: String| Purpose::from_static(Box::leak(name.into_boxed_str()));
            let (purpose_a, purpose_b) = (fixed(purpose_a), fixed(purpose_b));
            let (token, other) = (LinkToken::generate(), LinkToken::generate());
            let stored = hasher().link(&purpose_a, &token);

            prop_assert_eq!(stored.len(), 64);
            prop_assert_eq!(hasher().link(&purpose_b, &token) == stored, purpose_a == purpose_b);
            prop_assert_ne!(hasher().link(&purpose_a, &other), stored);
        }

        #[test]
        fn only_well_formed_link_tokens_are_read(input in "[0-9a-zA-Z]{40,46}|\\PC{0,50}") {
            let shaped = input.len() == 43 && input.bytes().all(|c| c.is_ascii_alphanumeric());

            prop_assert_eq!(LinkToken::from_input(&input).is_some(), shaped);
        }
    }

    /// Every character of the alphabet turns up about equally often. With 31,000 draws per
    /// character, a count more than 6% off would be a 10-sigma accident.
    #[test]
    fn code_characters_are_evenly_drawn() {
        let config = EmailCodeConfig {
            code_length: 64,
            ..EmailCodeConfig::default()
        };
        let mut counts = [0_u32; 256];
        let codes = 31 * 31_000 / 64;
        for _ in 0..codes {
            for byte in Code::generate(&config).expose().bytes() {
                counts[usize::from(byte)] += 1;
            }
        }

        let expected = f64::from(codes * 64) / 31.0;
        for character in config.alphabet.bytes() {
            let count = f64::from(counts[usize::from(character)]);
            assert!(
                (count - expected).abs() < expected * 0.06,
                "{} drawn {count} times",
                char::from(character)
            );
        }
    }

    #[test]
    fn link_tokens_are_256_bits_and_round_trip() {
        let token = LinkToken::generate();

        assert_eq!(token.expose().len(), 43);
        assert!(62_f64.log2() * 43.0 >= 256.0);
        assert_eq!(LinkToken::from_input(token.expose()), Some(token.clone()));
        assert_ne!(token, LinkToken::generate());
    }

    #[test]
    fn hashes_depend_on_the_key_and_never_show_the_secret() {
        let token = LinkToken::generate();
        let other = Hasher::new(random_key().as_bytes());

        let sign_in = Purpose::sign_in();

        assert_ne!(hasher().link(&sign_in, &token), other.link(&sign_in, &token));
        assert_eq!(hasher().link(&sign_in, &token), hasher().link(&sign_in, &token));
        assert!(!hasher().link(&sign_in, &token).contains(token.expose()));
        assert_eq!(format!("{token:?}"), "LinkToken(redacted)");
        assert_eq!(format!("{:?}", hasher()), "Hasher(redacted)");
    }

    /// The same characters split differently between the parts must not hash alike.
    #[test]
    fn parts_are_length_prefixed() {
        let code = Code::from_input("ABCDEF", &EmailCodeConfig::default()).unwrap();
        let hash = |email, purpose| hasher().code(&Email::parse(email).unwrap(), &Purpose::from_static(purpose), &code);

        assert_ne!(hash("a@b.testx", "y"), hash("a@b.test", "xy"));
    }
}
