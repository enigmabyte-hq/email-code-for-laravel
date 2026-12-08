//! Passwordless sign-in by emailed one-time code or magic link, for [Laravel for Rust].
//!
//! The crate issues short codes (and, when turned on, magic-link tokens), keeps only keyed hashes
//! of them, and redeems each at most once. Sending the email, finding or creating the account and
//! starting the session stay in your application. See the README for a walk-through.
//!
//! With the default `laravel` feature, register [`EmailCodeServiceProvider`] and inject
//! [`EmailCodes`]. Without it, the crate is a framework-free [`Engine`] over a [`Store`] you provide.
//!
//! [Laravel for Rust]: https://laravel.com/rust

mod engine;
mod identity;
#[cfg(feature = "laravel")]
mod laravel_package;
mod memory;
mod policy;
mod resend;
mod secret;

pub use engine::{Attempt, Challenge, Engine, Error, Issue, NewChallenge, Rejection, Snapshot, Store, Verdict};
pub use identity::{Email, InvalidEmail, InvalidPurpose, Purpose};
#[cfg(feature = "laravel")]
pub use laravel_package::{DatabaseStore, EmailCodeConfig, EmailCodeServiceProvider, EmailCodes, purge};
pub use memory::MemoryStore;
pub use policy::{DEFAULT_ALPHABET, InsecurePolicy, MAXIMUM_TTL, MINIMUM_SAFETY_FACTOR, Policy, Redemption};
pub use resend::{Resend, ResendPolicy, Throttle, UnixSeconds};
pub use secret::{Code, Digest, Hasher, LinkToken, WeakKey};
