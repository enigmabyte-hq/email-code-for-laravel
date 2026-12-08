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

The crate makes codes and links, remembers them safely, and decides whether one is good. It ships a service provider, its configuration, one migration, and a command that prunes old rows.

Your application keeps the parts that are specific to it: the pages, the email, finding or creating the account, and starting the session.

## Security properties

- **Nothing redeemable is stored.** The database holds an HMAC-SHA-256 of each code and link token, under a key derived from `APP_KEY`. A copy of the database alone can't reveal a code or confirm a guess. Hashes are cleared as soon as the code is used, replaced or locked out.
- **Codes can't be guessed.** By default a code is 6 characters from 31 (no `0`/`O` or `1`/`I`/`L`), valid for 15 minutes, and burned after 5 wrong tries: about a 1 in 177 million chance for a guesser. The application **refuses to boot** with settings that give a guesser better than 1 in a million, so a 6-digit numeric code is rejected, with the length that would pass.
- **Attempts are counted before the code is compared**, in one atomic statement. Racing requests can't get extra guesses.
- **Single use.** Redeeming is one conditional update; of two requests with the same code, exactly one wins. A new email closes the previous one.
- **Bound to the address and purpose.** A code only works for the email it was sent to and for the purpose it was issued for (sign-in, account deletion, and so on).
- **Resend limits.** One address can be sent a new code after 30 seconds, then 60, 120 and so on up to 15 minutes, and at most 5 times an hour. On PostgreSQL an advisory lock makes the check and the send one step.
- **One answer for every failure.** `Verdict::Rejected` carries the reason for your logs; show the person `Rejection::MESSAGE` whatever it was.
- **Constant-time comparison**, operating-system randomness with rejection sampling (no character is likelier than another), secrets redacted from `Debug` output and zeroed when dropped, and `unsafe` code forbidden crate-wide.
- **Magic links carry 256 random bits** and are redeemed only when you call `verify_link`, which you do from a `POST`. See [Magic links](#magic-links).

It does not rate-limit by IP address, send email, or know whether an account exists. See [What you still need to do](#what-you-still-need-to-do).

## Installation

Requires Rust 1.99, Laravel for Rust 0.2, and PostgreSQL or SQLite. MySQL and MariaDB are not supported, because they lack `UPDATE ... RETURNING`.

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

Ask for the address and send the code. Answer the same way whether or not an account exists, so the form can't be used to find out who has one:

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

Two rules keep links safe:

1. **The `GET` must do nothing.** Mail scanners and browsers open links on their own. Make the linked page show a "Sign in" button that submits a form, and call `codes.verify_link(&token)` only in the `POST` that the button sends, behind CSRF protection. The verdict tells you the address and purpose.
2. **Decide what the first use closes.** By default, using the link closes the code and the other way round. Mail apps often open the link in a different browser than the one waiting for the code; set `EMAIL_CODE_EACH_SECRET_ONCE=true` to let the code and the link each work once, so the waiting browser can still sign in.

Because the token is in the URL, set `Referrer-Policy: no-referrer` (or `same-origin`) on the page, and keep the path out of your access logs if you can.

## Other purposes

Use a purpose of your own to confirm something sensitive by email. A code issued for one purpose is never accepted for another:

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
| `EMAIL_CODE_RESEND_COOLDOWN` | `30` | Seconds before a second send to the same address |
| `EMAIL_CODE_RESEND_COOLDOWN_FACTOR` | `2` | What the wait is multiplied by for each further send |
| `EMAIL_CODE_RESEND_COOLDOWN_MAX` | `900` | Longest wait between two sends, in seconds |
| `EMAIL_CODE_RESEND_WINDOW` | `3600` | Rolling window that caps sends, in seconds |
| `EMAIL_CODE_RESEND_MAX` | `5` | Sends to one address per window |
| `EMAIL_CODE_PRUNE` | `true` | Schedule `email-code:purge` hourly |

Or set them in code with `config.section_mut::<EmailCodeConfig>()` in `with_config`. Whichever way, the boot check applies: codes must give a guesser no better than 1 chance in 1,000,000 across all allowed attempts, and that floor is not configurable.

`EmailCodes` runs its queries on whichever connection is the default where you call it, so it joins your transaction and follows `db::using_connection(..)`.

## What you still need to do

- **Rate-limit the two endpoints by IP address** with the framework's `Throttle` middleware. The crate limits per address and per code; only you can see the client.
- **Trim the email.** Say what the code is for, that it expires, and that nobody from your service will ask for it. Don't put the code in the subject line if you send links too.
- **Regenerate the session** when you log the person in, and check that your login path does.
- **Keep `APP_KEY` secret and stable.** Rotating it invalidates the codes in flight, which only costs people a new email.
- **Treat the stored email as personal data.** `email_code_challenges` holds each address that asked for a code, for up to an hour after the last request. Keep `email-code:purge` scheduled.

## Using the core without Laravel

With `default-features = false` the crate has no framework dependency. Implement `Store` for your database (seven small, individually atomic operations) and drive `Engine` yourself with a `Hasher` and a `Policy`. `MemoryStore` is included for tests.

## How it is tested

- **Property-based tests** (`proptest`) cover the pieces: every code character is equally likely, typed codes normalise the same way however they are spaced, a policy passes exactly when its keyspace is large enough, and no schedule of requests gets past the resend limits.
- **Model-based tests** play thousands of random sequences of sends, right and wrong codes, codes from older emails or other addresses, link opens, waits and purges against both the engine and a small reference model written straight from the rules above. They must agree at every step. The same sequences run through the real SQL on SQLite and PostgreSQL.

```shell
cargo test                                   # SQLite
DATABASE_URL=postgres://... cargo test       # PostgreSQL
cargo test --no-default-features             # the framework-free core
```

## Security

Please report vulnerabilities privately. See [SECURITY.md](SECURITY.md).

## Credits

The design follows [pushery/email-magic-link-for-laravel](https://github.com/pushery/email-magic-link-for-laravel), a PHP package (MIT, © 2026 Pushery). No code is shared; see [NOTICE](NOTICE).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you say otherwise, any contribution you submit for inclusion is dual licensed the same way, without additional terms.
