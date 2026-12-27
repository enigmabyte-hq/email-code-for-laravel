# Changelog

What changed in each release, and what an application has to change to move to it.

## 0.7.0 (unreleased)

### Changed

- Built on Laravel for Rust 0.7. There is no 0.6.0 of this crate: Laravel for Rust 0.6 and 0.7 came out within a day of each other.

### Upgrading from 0.5

- Move the application to Laravel for Rust 0.7 (`laravel-rust = "0.7"`) and follow its upgrade guide for 0.6 and 0.7. Nothing in this crate's API changed.

## 0.5.0 (2026-12-23)

### Changed

- Built on Laravel for Rust 0.5.

### Upgrading from 0.4

- Move the application to Laravel for Rust 0.5 (`laravel-rust = "0.5"`) and follow its upgrade guide. Nothing in this crate's API changed.

## 0.4.0 (2026-12-16)

### Changed

- Built on Laravel for Rust 0.4.

### Upgrading from 0.3

- Move the application to Laravel for Rust 0.4 (`laravel-rust = "0.4"`) and follow its upgrade guide. Nothing in this crate's API changed.

## 0.3.0 (2026-12-12)

### Changed

- `Verdict::Accepted` carries a `VerifiedEmail` instead of an `Email`. Only `verify_code` and `verify_link` make one.
- `verify_code` and `verify_link` return an error when they are called inside a database transaction the caller opened. `EMAIL_CODE_JOIN_TRANSACTIONS=true` makes them join that transaction instead.
- `Purpose` is a `Copy` type that holds a `&'static str`. `Purpose::new` and `InvalidPurpose` are removed.
- `SubmittedLink::deliberate` is removed. A handler gets a `SubmittedLink` only on a route registered with `post_link`.
- `Code::from_input` and `LinkToken::from_input` are private.
- `EmailCodes::with_config` is removed. A purpose's own settings are set once, with `EmailCodeConfig::purpose`, and `issue`, `verify_code` and `verify_link` use them for that purpose.
- `EmailCodeConfig`, `Challenge`, `Rejection` and `InsecureConfig` are `#[non_exhaustive]`.
- The stored hash of a link covers the purpose it was sent for as well as its token.
- `verify_link` and `link_email` take a link only from the newest challenge sent to its address for the purpose, as `verify_code` does for a code.
- The check at startup also compares the number of possible codes with the wrong codes the limits allow one address in a day: `EMAIL_CODE_WRONG_CODES_PER_DAY`, or 24 times `EMAIL_CODE_SENDS_PER_HOUR` times `EMAIL_CODE_MAX_ATTEMPTS` when that is lower or the daily limit is off. There must be at least 1,000,000 codes for each. A refusal is `InsecureConfig::GuessableInADay`.

### Added

- `Purpose::from_static`, a `const fn`, and `Limits`, a const check of the time to live and the per-address limits.
- `Email::is_exactly`, also on `VerifiedEmail`, to compare the address stored on a row an account lookup returned.
- `EmailCodeConfig::purpose` and `PurposeSettings`, the rules, limits and link settings one purpose sets differently, and `EmailCodeConfig::for_purpose`, the settings in force for a purpose. The boot check covers every purpose.
- `#[must_use]` on `Issue` and `Verdict`.

### Upgrading from 0.2

- Take the address from an accepted verdict as a `VerifiedEmail`: `email.as_str()` reads it and `email.into_email()` gives the `Email`.
- Call `verify_code` and `verify_link` outside your own `db::transaction` closures and outside middleware that wraps the request in a transaction, or set `EMAIL_CODE_JOIN_TRANSACTIONS=true`. The compiler does not report this one: the call returns an error when it runs.
- Replace `Purpose::new("name")?` with `Purpose::from_static("name")`, usually in a `const`.
- Replace `codes.with_config(settings)?` with `config.section_mut::<EmailCodeConfig>().purpose(PURPOSE)` in `with_config`, setting `rules`, `limits`, `links` or `each_secret_once` there, and call the injected `EmailCodes` for every purpose.
- Replace `SubmittedLink::deliberate(..)` with a `POST` to a `post_link` route that has the token in its path.
- Replace `EmailCodeConfig { field: value, ..other }` with assignments to the value from `config.section_mut::<EmailCodeConfig>()` or from `EmailCodeConfig::default()`. `with_rules` and `with_limits` work as before.
- Add a wildcard arm to a `match` on `Rejection` or `InsecureConfig`.
- Links sent before the upgrade are rejected, because a link is now stored as a hash of its token and its purpose. Codes sent before it still work. A link lasts `EMAIL_CODE_TTL` at most, 15 minutes by default.
- If the application no longer starts and names `EMAIL_CODE_LENGTH`, lengthen the code to what the message says, or lower the limit it names. The defaults pass. Seven digits with the default limits do not: they need `EMAIL_CODE_WRONG_CODES_PER_DAY=10` or eight digits.

## 0.2.0 (2026-12-09)

### Changed

- A magic link is redeemed by `verify_link(&link, &purpose)`, which takes a `SubmittedLink` from a route registered with `post_link` and the purpose the link was sent for.
- `Email::parse` accepts ASCII local parts and writes an international domain in its `xn--` form.
- `Code` and `LinkToken` implement `Serialize` and not `Deserialize`, so they can be fields of a mailable and not of a queued job.

### Added

- `EmailCodes::link_email`, the address an open link was sent to.
- `EMAIL_CODE_WRONG_CODES_PER_DAY`, a daily limit on wrong codes for one address across its challenges.
- A `max_attempts` column on `email_code_challenges`, added by a migration.

### Upgrading from 0.1

- Run `laravel migrate`.
- Register the route that redeems a link with `route.post_link("/your/path/{token}", handler)` and take a `SubmittedLink` as the handler's first argument.
- Pass the purpose to `verify_link`.

## 0.1.1 (2026-12-09)

- Builds on Laravel for Rust 0.3.

## 0.1.0 (2026-12-08)

- First release: codes and magic links, the `email_code_challenges` table, the `email-code:purge` command and the `EMAIL_CODE_*` settings.
