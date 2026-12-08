//! Who a challenge is for and what it lets them do.

use std::fmt;

/// An email address in the one form the crate compares and stores: trimmed and lowercased.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Email(String);

/// The input wasn't usable as an email address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("that is not a usable email address")]
pub struct InvalidEmail;

impl Email {
    /// Normalises an address. This checks shape only (one `@` with something on both sides, no
    /// spaces or control characters, at most 254 bytes); whether mail arrives is what the code proves.
    pub fn parse(input: &str) -> Result<Self, InvalidEmail> {
        let email = input.trim().to_lowercase();
        let shaped = email.len() <= 254
            && !email.chars().any(|c| c.is_whitespace() || c.is_control())
            && matches!(email.split_once('@'), Some((local, domain)) if !local.is_empty() && !domain.is_empty() && !domain.contains('@'));

        shaped.then_some(Self(email)).ok_or(InvalidEmail)
    }

    /// The normalised address.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Email {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What redeeming a challenge allows, such as signing in or confirming an account deletion. A code
/// sent for one purpose is never accepted for another.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Purpose(String);

/// The input wasn't usable as a purpose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a purpose is 1 to 64 lowercase ASCII letters, digits, hyphens or underscores")]
pub struct InvalidPurpose;

impl Purpose {
    /// Signing in.
    #[must_use]
    pub fn sign_in() -> Self {
        Self("sign-in".to_owned())
    }

    /// A purpose of your own, such as `delete-account`.
    pub fn new(name: &str) -> Result<Self, InvalidPurpose> {
        let shaped = (1..=64).contains(&name.len())
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_');

        shaped.then(|| Self(name.to_owned())).ok_or(InvalidPurpose)
    }

    /// The purpose's name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn addresses_are_trimmed_and_lowercased() {
        let email = Email::parse("  Ada@Example.TEST \n").unwrap();

        assert_eq!(email.as_str(), "ada@example.test");
        assert_eq!(email.to_string(), "ada@example.test");
    }

    #[test]
    fn input_that_is_not_shaped_like_an_address_is_refused() {
        for input in [
            "",
            "ada",
            "@example.test",
            "ada@",
            "@",
            "ada@example@test",
            "a da@example.test",
            "ada@exam ple.test",
            "ada@example.test\u{0}",
            "ada\t@example.test",
            "ada\u{a0}@example.test",
            "ada\u{7}@example.test",
        ] {
            assert_eq!(Email::parse(input), Err(InvalidEmail), "{input:?}");
        }
    }

    #[test]
    fn an_address_may_be_254_bytes_and_no_longer() {
        let address = |local: usize| format!("{}@example.test", "a".repeat(local));

        assert_eq!(Email::parse(&address(241)).unwrap().as_str().len(), 254);
        assert_eq!(Email::parse(&address(242)), Err(InvalidEmail));
    }

    #[test]
    fn purposes_are_short_lowercase_names() {
        assert_eq!(Purpose::sign_in().as_str(), "sign-in");
        assert_eq!(Purpose::new("delete_account-2").unwrap().as_str(), "delete_account-2");
        assert!(Purpose::new(&"a".repeat(64)).is_ok());

        for name in ["", "Sign-in", "sign in", "sign.in", "sígn", &"a".repeat(65)] {
            assert_eq!(Purpose::new(name), Err(InvalidPurpose), "{name:?}");
        }
    }

    proptest! {
        /// Whatever is typed, a parsed address is already in its normal form, has one `@` with
        /// something on each side, and fits the column.
        #[test]
        fn parsed_addresses_are_normal_and_well_shaped(input in "\\PC{0,40}@?\\PC{0,40}") {
            if let Ok(email) = Email::parse(&input) {
                let (local, domain) = email.as_str().split_once('@').unwrap();
                prop_assert!(!local.is_empty() && !domain.is_empty() && !domain.contains('@'));
                prop_assert!(email.as_str().len() <= 254);
                prop_assert!(!email.as_str().chars().any(|c| c.is_whitespace() || c.is_control()));
                prop_assert_eq!(Email::parse(email.as_str()), Ok(email.clone()));
            }
        }

        /// Case and surrounding space never make two addresses out of one.
        #[test]
        fn case_and_padding_do_not_change_the_address(local in "[a-z0-9.+_-]{1,20}", domain in "[a-z0-9-]{1,20}\\.[a-z]{2,6}") {
            let plain = Email::parse(&format!("{local}@{domain}")).unwrap();
            let shouted = Email::parse(&format!("  {}@{} ", local.to_uppercase(), domain.to_uppercase())).unwrap();

            prop_assert_eq!(plain, shouted);
        }
    }
}
