//! Passwordless sign-in by emailed one-time code or magic link, for [Laravel for Rust].
//!
//! Register [`EmailCodeServiceProvider`] and inject [`EmailCodes`]. It issues short codes (and,
//! when turned on, magic-link tokens), keeps only keyed hashes of them, and redeems each at most
//! once. Sending the email, finding or creating the account and starting the session stay in your
//! application. See the README for a walk-through.
//!
//! [Laravel for Rust]: https://laravel.com/rust

mod codes;
mod config;
mod identity;
mod link;
mod provider;
mod secret;

pub use codes::{Challenge, EmailCodes, Issue, Rejection, Verdict};
pub use config::{
    CodeRules, DEFAULT_ALPHABET, EmailCodeConfig, InsecureConfig, Limits, MAXIMUM_TTL, MINIMUM_SAFETY_FACTOR,
    PurposeSettings,
};
pub use identity::{Email, InvalidEmail, Purpose, VerifiedEmail};
pub use link::{LinkHandler, LinkRoutes, SubmittedLink};
pub use provider::{EmailCodeServiceProvider, purge};
pub use secret::{Code, LinkToken};
