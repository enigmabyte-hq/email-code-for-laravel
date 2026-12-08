# email-code-for-laravel

Passwordless sign-in for [Laravel for Rust](https://laravel.com/rust): the person types their email address, gets a short code (and, if you turn it on, a magic link), and is signed in. No passwords to store, reset or leak.

> [!NOTE]
> This is a package for **Laravel for Rust** (the `laravel-rust` crate, in beta), not for PHP Laravel. Until 1.0 its API may change between minor versions.

```rust
let challenge = match codes.issue(&email, &Purpose::sign_in()).await? {
    Issue::Sent(challenge) => challenge,
    Issue::Throttled { retry_after, .. } => return wait(retry_after),
};
mail::to(email.as_str()).send(SignInCode::new(&challenge)).await?;

// Later, when the person types the code:
if codes.verify_code(&email, &Purpose::sign_in(), &form.code).await?.is_accepted() {
    // Find or create the account for `email` and start the session.
}
```

## What it does, and what stays yours

The crate generates codes and links, stores a keyed hash of each one (never the code or link itself), and checks what a visitor submits against it. It ships a service provider, its configuration, one migration, and a command that prunes old rows.

Your application keeps the parts that are specific to it: the pages, the email, finding or creating the account, and starting the session.

## Security design

This is what the crate is designed to do. It is not a guarantee: the crate has not had an independent security audit, it is version 0.1, and how safe sign-in is in your application also depends on the parts that stay yours. If you find a case where it doesn't do what is described here, please report it as [SECURITY.md](SECURITY.md) says.

- **Store only hashes.** The database is meant to hold an HMAC-SHA-256 of each code and link token, under a key derived from `APP_KEY`, and never the code or token itself. The aim is that a copy of the database without `APP_KEY` is not enough to recover a code or check a guess. Hashes are cleared when the code is used, replaced or locked out.
- **Make codes hard to guess.** By default a code is 6 characters from 31 (no `0`/`O` or `1`/`I`/`L`), valid for 15 minutes, and burned after 5 wrong tries, which gives a guesser roughly 1 chance in 177 million per challenge. The application refuses to boot with settings that would give a guesser better than 1 in a million per challenge, so a 6-digit numeric code is rejected, with the length that would pass. This limits guessing against one challenge; it does not stop someone requesting many challenges, which is what the send limits and your own rate limiting are for.
- **Count attempts under a lock.** The newest challenge is locked while a guess is checked and counted (a row lock, or SQLite's write lock), with the aim that racing requests are handled one at a time and don't get extra guesses.
- **Single use.** Redeeming happens under the same lock, so that of two requests with the same code, one should win. A new email closes the previous one.
- **Bind to the address and purpose.** A code is meant to work only for the email it was sent to and the purpose it was issued for (sign-in, account deletion, and so on).
- **Limit sends.** By default one address can be sent a new code 30 seconds after the last one, and about 5 an hour. This uses Laravel's rate limiter, so it lives in your cache store and is only as reliable as that store.
- **Keep look-alike addresses apart.** Rows are found by a keyed hash of the address and purpose, not by comparing the address as text, so that a database that ignores case or accents (MySQL and MariaDB by default) doesn't treat `josé@` and `jose@` as the same recipient.
- **One answer for every failure.** `Verdict::Rejected` carries the reason for your logs; `Rejection::MESSAGE` is one message to show the person whatever the reason was. The crate does not try to make the timing of different failures identical.
- **Careful handling of secrets.** Hashes are compared in constant time, codes and tokens come from operating-system randomness through Laravel's `str::random` with every character equally likely, secrets are redacted from `Debug` output and zeroed when dropped on a best-effort basis, and `unsafe` code is forbidden crate-wide.
- **Magic links.** A link token is 43 random characters (about 256 bits) and is redeemed only when you call `verify_link`, which you should do from a `POST`. See [Magic links](#magic-links).

What it does not do: rate-limit by IP address, send email, know whether an account exists, or protect a code once it is in someone's inbox. Anyone who can read the person's email can sign in as them. See [What you still need to do](#what-you-still-need-to-do).

## Installation

Requires Rust 1.99 and Laravel for Rust 0.2. It works on every database Laravel does: PostgreSQL, MySQL, MariaDB and SQLite.

```toml
[dependencies]
email-code-for-laravel = { git = "https://github.com/enigmabyte-hq/email-code-for-laravel", tag = "v0.1.0" }
```

Register the provider in `src/app.rs`:

```rust
Application::configure()
    .with_providers(|providers| {
        providers.add(email_code_for_laravel::EmailCodeServiceProvider);
    })
```

Then run `laravel migrate`. The provider adds the `email_code_challenges` table, the `email-code:purge` command, and an hourly schedule for it.

If your application logs in to the database as a role that doesn't own its tables, grant that role `SELECT, INSERT, UPDATE, DELETE` on `email_code_challenges` and `USAGE` on its `id` sequence in a migration of your own, dated after `2026_12_08`.

## Signing in with a code

Ask for the address and send the code. Answer the same way whether or not an account exists, so the form is harder to use for finding out who has one:

```rust
use email_code_for_laravel::{Email, EmailCodes, Issue, Purpose};
use laravel::container::Inject;
use laravel::mail;
use laravel::prelude::*;

pub async fn store(codes: Inject<EmailCodes>, form: Valid<RequestCode>) -> laravel::Result<Redirect> {
    let email = Email::parse(&form.email).map_err(|error| laravel::abort_with(422, error.to_string()))?;

    if let Issue::Sent(challenge) = codes.issue(&email, &Purpose::sign_in()).await? {
        mail::to(email.as_str())
            .send(SignInCode { code: challenge.code.expose().to_owned() })
            .await?;
    }

    Ok(Redirect::to("/login/code"))
}
```

`challenge.code` exists in the clear only here. Send the email directly instead of queueing it, or the code sits in your queue table until a worker picks it up.

Then check what the person typed. Spaces, hyphens and lowercase are fine:

```rust
use email_code_for_laravel::{Rejection, Verdict};

pub async fn verify(codes: Inject<EmailCodes>, form: Valid<EnterCode>) -> laravel::Result<Redirect> {
    let email = Email::parse(&form.email).map_err(|error| laravel::abort_with(422, error.to_string()))?;

    match codes.verify_code(&email, &Purpose::sign_in(), &form.code).await? {
        Verdict::Accepted { email, .. } => {
            // The person controls `email`. Find or create its account, then log them in.
            Ok(Redirect::to("/dashboard"))
        }
        Verdict::Rejected(reason) => {
            tracing::info!(?reason, "sign-in code rejected");
            Err(laravel::abort_with(422, Rejection::MESSAGE))
        }
    }
}
```

## Magic links

Set `EMAIL_CODE_LINKS=true` and each challenge also carries `challenge.link`, a token to put in a URL of your own:

```rust
let url = format!("{}/login/link/{}", config.app.url, link.expose());
```

Two rules matter for links:

1. **The `GET` must do nothing.** Mail scanners and browsers open links on their own. Make the linked page show a "Sign in" button that submits a form, and call `codes.verify_link(&token)` only in the `POST` that the button sends, behind CSRF protection. The verdict tells you the address and purpose.
2. **Decide what the first use closes.** By default, using the link closes the code and the other way round. Mail apps often open the link in a different browser than the one waiting for the code; set `EMAIL_CODE_EACH_SECRET_ONCE=true` to let the code and the link each work once, so the waiting browser can still sign in.

Because the token is in the URL, set `Referrer-Policy: no-referrer` (or `same-origin`) on the page, and keep the path out of your access logs if you can.

## Other purposes

Use a purpose of your own to confirm something sensitive by email. A code issued for one purpose is designed not to be accepted for another:

```rust
let deleting = Purpose::new("delete-account")?;
codes.issue(&email, &deleting).await?;
```

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `EMAIL_CODE_LENGTH` | `6` | Characters in a code |
| `EMAIL_CODE_ALPHABET` | `ABCDEFGHJKMNPQRSTUVWXYZ23456789` | Characters codes are drawn from: distinct ASCII capitals and digits |
| `EMAIL_CODE_TTL` | `900` | Seconds a code or link stays valid (at most 86400) |
| `EMAIL_CODE_MAX_ATTEMPTS` | `5` | Wrong codes before the challenge is burned |
| `EMAIL_CODE_LINKS` | `false` | Also issue a magic-link token |
| `EMAIL_CODE_EACH_SECRET_ONCE` | `false` | Let the code and the link each work once |
| `EMAIL_CODE_SEND_COOLDOWN` | `30` | Seconds before another send to the same address (`0` turns it off) |
| `EMAIL_CODE_SENDS_PER_HOUR` | `5` | Sends to one address per hour (`0` turns it off) |
| `EMAIL_CODE_TRANSACTION_ATTEMPTS` | `5` | Times a redeem or send transaction is run if the database aborts it for a deadlock |
| `EMAIL_CODE_PRUNE` | `true` | Schedule `email-code:purge` hourly |

Or set them in code with `config.section_mut::<EmailCodeConfig>()` in `with_config`. Whichever way, the boot check applies: codes must give a guesser no better than 1 chance in 1,000,000 across all allowed attempts, and that floor is not configurable.

Values from the environment can only be checked when the application starts. If you fix the alphabet, code length and attempts in code, `CodeRules` runs the same check when the application is compiled, so a weak combination fails the build:

```rust
use email_code_for_laravel::{CodeRules, EmailCodeConfig};

const RULES: CodeRules<'static> = CodeRules {
    alphabet: "0123456789",
    code_length: 8,
    max_attempts: 3,
}
.checked(); // six digits here would be a compile error

Application::configure()
    .with_config(|config| {
        let settings = config.section_mut::<EmailCodeConfig>();
        *settings = settings.clone().with_rules(RULES);
    })
```

`EmailCodes::config()` returns the settings in force, and `EmailCodes::with_config(..)` gives the same service under other settings for one purpose.

`EmailCodes` runs its queries on whichever connection is the default where you call it, so it joins your transaction and follows `db::using_connection(..)`. Don't roll that transaction back after a rejection, or the wrong attempt it counted is forgotten.

## What you still need to do

- **Rate-limit the two endpoints by IP address** with the framework's `Throttle` middleware. The crate limits per address and per code; only you can see the client.
- **Trim the email.** Say what the code is for, that it expires, and that nobody from your service will ask for it. Don't put the code in the subject line if you send links too.
- **Regenerate the session** when you log the person in, and check that your login path does.
- **Keep `APP_KEY` secret and stable.** Rotating it invalidates the codes in flight, which only costs people a new email.
- **Treat the stored email as personal data.** `email_code_challenges` holds each address that asked for a code, until the challenge expires and the next hourly purge runs. Keep `email-code:purge` scheduled.

## How it is tested

Tests show the cases they cover, not the absence of bugs.

- **Property-based tests** (`proptest`) cover the pieces: every code character is equally likely, typed codes normalise the same way however they are spaced, hashes are bound to the address and purpose, and settings pass exactly when they meet the guessing limit.
- **Model-based tests** play random sequences of sends, right and wrong codes, codes from older emails or other addresses, link opens, waits and purges against the real service and a small reference model written straight from the rules above. They must agree at every step.
- **A concurrency test** commits a challenge and lets many guesses and redemptions race on separate connections, checking that one redemption wins and no more guesses are counted than allowed. Removing the locking makes it fail.
- **Mutation testing** (`cargo-mutants`, at a pinned version) changes the code one small piece at a time and expects a test to fail each time. A change that survives is behaviour no test pins down. It takes about 20 minutes, so it is a separate workflow started by hand before a release. The release workflow doesn't run it, but refuses to build unless it has passed on the commit being released.
- **Database differences are tested.** The whole suite runs in CI once each on SQLite, PostgreSQL, MySQL and MariaDB, so the same random sequences must give the same answers on all four. Two more properties aim at where databases differ: addresses that some collations treat as equal (accents, case, look-alike letters) are checked not to share a challenge, and that any address, purpose and expiry time comes back exactly as it went in.

```shell
cargo test                                          # SQLite
DATABASE_URL=postgres://... cargo test              # PostgreSQL
DATABASE_URL=mysql://... cargo test                 # MySQL
DATABASE_URL=mariadb://... cargo test               # MariaDB
EMAIL_CODE_TEST_CASES=2000 cargo test --test model  # a longer random run
```

## Security

Please report vulnerabilities privately. See [SECURITY.md](SECURITY.md).

## Credits

The design follows [pushery/email-magic-link-for-laravel](https://github.com/pushery/email-magic-link-for-laravel), a PHP package (MIT, © 2026 Pushery). No code is shared; see [NOTICE](NOTICE).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you say otherwise, any contribution you submit for inclusion is dual licensed the same way, without additional terms.
