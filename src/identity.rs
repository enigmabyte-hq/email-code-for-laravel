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
