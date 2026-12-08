//! Making codes and link tokens, and the keyed hashes that are all the database ever holds of them.

use std::fmt;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::identity::{Email, Purpose};
use crate::policy::Policy;

const KEY_CONTEXT: &[u8] = b"email-code-for-laravel/v1/hash-key";
const LINK_TOKEN_BYTES: usize = 32;

/// A one-time code as the person reads and types it. Its `Debug` output hides the value.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct Code(String);

/// A magic-link token: 256 random bits as 64 hex characters. Its `Debug` output hides the value.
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

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(redacted)"))
            }
        }
    };
}

secret_text!(Code);
secret_text!(LinkToken);

impl Code {
    /// Draws a code from the policy's alphabet, every code equally likely.
    pub fn generate(policy: &Policy) -> Result<Self, getrandom::Error> {
        let alphabet = policy.alphabet.as_bytes();
        let mut code = String::with_capacity(policy.code_length);
        let mut bytes = [0_u8; 64];

        while code.len() < policy.code_length {
            getrandom::fill(&mut bytes)?;
            let missing = policy.code_length - code.len();
            code.extend(
                bytes
                    .iter()
                    .filter_map(|&byte| pick(byte, alphabet.len()))
                    .take(missing)
                    .map(|index| char::from(alphabet[index])),
            );
        }
        bytes.zeroize();

        Ok(Self(code))
    }

    /// What a person typed, as the code it would be: spaces and hyphens dropped, letters capitalised.
    /// Returns `None` when it couldn't be a code under this policy, whatever the stored one is.
    #[must_use]
    pub fn from_input(input: &str, policy: &Policy) -> Option<Self> {
        let code: String = input
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| c.to_ascii_uppercase())
            .collect();

        let fits = code.len() == policy.code_length && code.bytes().all(|c| policy.alphabet.as_bytes().contains(&c));

        fits.then_some(Self(code))
    }
}

/// Maps a random byte to an index below `size`, or to nothing when using the byte would make low
/// indexes likelier than high ones.
pub(crate) fn pick(byte: u8, size: usize) -> Option<usize> {
    debug_assert!((1..=256).contains(&size));
    let limit = 256 - 256 % size;

    (usize::from(byte) < limit).then(|| usize::from(byte) % size)
}

impl LinkToken {
    /// Draws a new token.
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0_u8; LINK_TOKEN_BYTES];
        getrandom::fill(&mut bytes)?;
        let token = hex(&bytes);
        bytes.zeroize();

        Ok(Self(token))
    }

    /// A token as it arrived in a request. Returns `None` when it isn't shaped like one.
    #[must_use]
    pub fn from_input(input: &str) -> Option<Self> {
        let shaped =
            input.len() == LINK_TOKEN_BYTES * 2 && input.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));

        shaped.then(|| Self(input.to_owned()))
    }
}

/// The keyed hash of a secret, as lowercase hex. Safe to store: without the key it can't be turned
/// back into the secret or checked against a guess.
#[derive(Clone, PartialEq, Eq)]
pub struct Digest(String);

impl Digest {
    /// The 64 hex characters to store.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `stored` is this digest, compared in constant time.
    #[must_use]
    pub fn matches(&self, stored: &str) -> bool {
        self.0.as_bytes().ct_eq(stored.as_bytes()).into()
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Digest(redacted)")
    }
}

/// The key that was too short to hash with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the application key must be at least 16 bytes")]
pub struct WeakKey;

/// Hashes codes and link tokens under a key derived from the application's key, so a copy of the
/// database alone can neither reveal a secret nor confirm a guess.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct Hasher {
    key: [u8; 32],
}

impl fmt::Debug for Hasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Hasher(redacted)")
    }
}

impl Hasher {
    /// Derives the hashing key from the application's key. The application key itself is never
    /// used to hash, so these hashes say nothing about anything else it protects.
    pub fn new(application_key: &[u8]) -> Result<Self, WeakKey> {
        if application_key.len() < 16 {
            return Err(WeakKey);
        }

        let mut mac = Hmac::<Sha256>::new_from_slice(application_key).expect("HMAC accepts keys of any length");
        mac.update(KEY_CONTEXT);

        Ok(Self {
            key: mac.finalize().into_bytes().into(),
        })
    }

    /// The hash of a code for one address and purpose. The same code for another address or
    /// purpose hashes differently, so a code can't be redeemed where it wasn't sent.
    #[must_use]
    pub fn code(&self, email: &Email, purpose: &Purpose, code: &Code) -> Digest {
        self.digest(b"code", &[email.as_str(), purpose.as_str(), code.expose()])
    }

    /// The hash of a link token.
    #[must_use]
    pub fn link(&self, token: &LinkToken) -> Digest {
        self.digest(b"link", &[token.expose()])
    }

    fn digest(&self, kind: &[u8], parts: &[&str]) -> Digest {
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.key).expect("HMAC accepts keys of any length");
        mac.update(kind);
        // Each part is preceded by its length, so no two lists of parts make the same message.
        for part in parts {
            mac.update(&(part.len() as u64).to_be_bytes());
            mac.update(part.as_bytes());
        }

        Digest(hex(&mac.finalize().into_bytes()))
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";

    bytes
        .iter()
        .flat_map(|byte| [DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 15)]])
        .map(char::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn hasher() -> Hasher {
        Hasher::new(&[7; 32]).unwrap()
    }

    proptest! {
        /// Over all 256 byte values, every index is picked equally often, so no character of a
        /// code is likelier than another.
        #[test]
        fn every_index_is_equally_likely(size in 2_usize..=64) {
            let mut counts = vec![0_u32; size];
            for byte in 0..=u8::MAX {
                if let Some(index) = pick(byte, size) {
                    counts[index] += 1;
                }
            }

            prop_assert!(counts.iter().all(|&count| count == counts[0] && count > 0));
        }

        #[test]
        fn generated_codes_follow_the_policy(length in 6_usize..=32) {
            let policy = Policy { code_length: length, ..Policy::default() };
            let code = Code::generate(&policy).unwrap();

            prop_assert_eq!(code.expose().len(), length);
            prop_assert!(code.expose().bytes().all(|c| policy.alphabet.as_bytes().contains(&c)));
            prop_assert_eq!(Code::from_input(code.expose(), &policy), Some(code));
        }

        /// However a person spaces, hyphenates or cases the code, it reads as the same code.
        #[test]
        fn typed_codes_ignore_spacing_and_case(
            breaks in prop::collection::vec(prop::sample::select(vec!["", " ", "-", "\t", " - "]), 7),
            lower in any::<bool>(),
        ) {
            let policy = Policy::default();
            let code = Code::generate(&policy).unwrap();
            let mut typed = String::new();
            for (index, character) in code.expose().chars().enumerate() {
                typed.push_str(breaks[index]);
                typed.push(if lower { character.to_ascii_lowercase() } else { character });
            }
            typed.push_str(breaks[6]);

            prop_assert_eq!(Code::from_input(&typed, &policy), Some(code));
        }

        #[test]
        fn input_that_is_not_a_code_is_refused(input in "\\PC{0,12}") {
            let policy = Policy::default();
            let cleaned: String = input.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
            let is_code = cleaned.len() == 6
                && cleaned.chars().all(|c| policy.alphabet.contains(c.to_ascii_uppercase()) && c.is_ascii());

            prop_assert_eq!(Code::from_input(&input, &policy).is_some(), is_code);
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
            let code = Code::generate(&Policy::default()).unwrap();
            let (a, b) = (Email::parse(&a).unwrap(), Email::parse(&b).unwrap());
            let (purpose_a, purpose_b) = (Purpose::new(&purpose_a).unwrap(), Purpose::new(&purpose_b).unwrap());
            let (first, second) = (hasher().code(&a, &purpose_a, &code), hasher().code(&b, &purpose_b, &code));

            prop_assert_eq!(first == second, a == b && purpose_a == purpose_b);
            prop_assert!(first.matches(first.as_str()));
            prop_assert_eq!(first.matches(second.as_str()), first == second);
        }

        #[test]
        fn only_well_formed_link_tokens_are_read(input in "[0-9a-fA-F]{60,68}|\\PC{0,70}") {
            let shaped = input.len() == 64 && input.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));

            prop_assert_eq!(LinkToken::from_input(&input).is_some(), shaped);
        }
    }

    #[test]
    fn link_tokens_are_256_bits_and_round_trip() {
        let token = LinkToken::generate().unwrap();

        assert_eq!(token.expose().len(), 64);
        assert_eq!(LinkToken::from_input(token.expose()), Some(token.clone()));
        assert_ne!(token, LinkToken::generate().unwrap());
    }

    #[test]
    fn hashes_depend_on_the_key_and_never_show_the_secret() {
        let token = LinkToken::generate().unwrap();
        let other = Hasher::new(&[8; 32]).unwrap();

        assert_ne!(hasher().link(&token), other.link(&token));
        assert_eq!(hasher().link(&token), hasher().link(&token));
        assert_eq!(format!("{token:?}"), "LinkToken(redacted)");
        assert_eq!(format!("{:?}", hasher()), "Hasher(redacted)");
        assert_eq!(format!("{:?}", hasher().link(&token)), "Digest(redacted)");
        assert_eq!(Hasher::new(&[1; 15]).unwrap_err(), WeakKey);
    }

    /// The same characters split differently between the parts must not hash alike.
    #[test]
    fn parts_are_length_prefixed() {
        let code = Code::from_input("ABCDEF", &Policy::default()).unwrap();
        let split =
            |email, purpose| hasher().code(&Email::parse(email).unwrap(), &Purpose::new(purpose).unwrap(), &code);

        assert_ne!(split("a@b.testx", "y"), split("a@b.test", "xy"));
    }
}
