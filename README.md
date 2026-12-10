# email-code-for-laravel

> [!WARNING]
> **Early beta.** This crate is in early beta. It may have issues, and releases may make breaking changes.

[![crates.io](https://img.shields.io/crates/v/email-code-for-laravel.svg)](https://crates.io/crates/email-code-for-laravel)
[![docs.rs](https://img.shields.io/docsrs/email-code-for-laravel)](https://docs.rs/email-code-for-laravel)

Passwordless sign-in for [Laravel for Rust](https://laravel.com/rust): the person types their email address, gets a short code (and, if you turn it on, a magic link), and is signed in. No passwords to store, reset or leak.

> [!NOTE]
> This is a package for **Laravel for Rust** (the `laravel-rust` crate, in beta), not for PHP Laravel. Until 1.0 its API may change between minor versions.

```rust
let challenge = match codes.issue(&email, &Purpose::sign_in()).await? {
    Issue::Sent(challenge) => challenge,
    Issue::Throttled(throttled) => return wait(throttled.retry_after()),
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

This is what the crate is designed to do. It is not a guarantee: the crate has not had an independent security audit, it is an early beta, and how safe sign-in is in your application also depends on the parts that stay yours. If you find a case where it doesn't do what is described here, please report it as [SECURITY.md](SECURITY.md) says.

- **Store only hashes.** The database is meant to hold an HMAC-SHA-256 of each code and link token, under a key derived from `APP_KEY`, and never the code or token itself. The aim is that a copy of the database without `APP_KEY` is not enough to recover a code or check a guess. Hashes are cleared when the code is used, replaced or locked out.
- **Make codes hard to guess.** By default a code is 6 characters from 31 (no `0`/`O` or `1`/`I`/`L`), valid for 15 minutes, and burned after 5 wrong tries, which gives a guesser roughly 1 chance in 177 million per challenge. The application refuses to boot with settings that would give a guesser better than 1 in a million per challenge, so a 6-digit numeric code is rejected, with the length that would pass. Across challenges, one address gets 25 wrong codes a day by default, counted in Laravel's rate limiter. Past that, codes for the address are refused, right or wrong, and no new ones are sent until the allowance comes back (one wrong code's worth about every hour). Someone who knows an address can use that up with 25 wrong guesses and keep its owner out for the day, so rate-limit by IP address too.
- **Count attempts under a lock.** The newest challenge is locked while a guess is checked and counted (a row lock, or SQLite's write lock), with the aim that racing requests are handled one at a time and don't get extra guesses.
- **Single use.** Redeeming happens under the same lock, so that of two requests with the same code, one should win. A new email closes the previous one.
- **Bind to the address and purpose.** A code is meant to work only for the email it was sent to and the purpose it was issued for (sign-in, account deletion, and so on).
- **Limit sends.** By default one address can be sent a new code 30 seconds after the last one, and about 5 an hour. This uses Laravel's rate limiter, so it lives in your cache store and is only as reliable as that store. The limits count requests for an address, whoever makes them, so they can also be used against that address: see [Locking someone out](#locking-someone-out).
- **Addresses in one form.** `Email::parse` lowercases the address, writes an international domain in its ASCII `xn--` form (as the mailer does), and refuses local parts with anything but ASCII letters, digits and ``!#$%&'*+/=?^_`{|}~-``. Rows are found by a keyed hash of the address and purpose, not by comparing the address as text. If your users table is on MySQL or MariaDB, whose default collations ignore accents, give its email column a binary collation (`table.string("email").collation("utf8mb4_bin")`). On any database, `email.is_exactly(&user.email)` says whether the row a lookup returned holds this address byte for byte.
- **One answer for every failure.** `Verdict::Rejected` carries the reason for your logs; `Rejection::MESSAGE` is one message to show the person whatever the reason was. The crate does not try to make the timing of different failures identical.
- **Careful handling of secrets.** Hashes are compared in constant time, codes and tokens come from operating-system randomness through Laravel's `str::random` with every character equally likely, secrets are redacted from `Debug` output and zeroed when dropped on a best-effort basis, and `unsafe` code is forbidden crate-wide.
- **Magic links.** A link token is 43 random characters (about 256 bits) and is redeemed only when you call `verify_link`. That takes a `SubmittedLink`, which a handler is only given on a `POST` route the crate registers, so redeeming from a `GET` doesn't compile. See [Magic links](#magic-links).

What it does not do: rate-limit by IP address, send email, know whether an account exists, or protect a code once it is in someone's inbox. Anyone who can read the person's email can sign in as them. See [What you still need to do](#what-you-still-need-to-do).

### Locking someone out

Someone who knows a person's address can stop them signing in. Five requests an hour use up that address's send limit, so the person's own requests are refused, and five wrong guesses at each code that does go out burn it before the person can use it. Twenty-five wrong guesses use up the address's wrong codes for the day, after which its codes are refused and no new ones are sent. Repeated, this keeps the person out for as long as it goes on.

The crate doesn't prevent this yet. Rate-limiting both endpoints by IP address (see [What you still need to do](#what-you-still-need-to-do)) makes it slower and costlier. Watch for many `Rejection::LockedOut` or `Issue::Throttled` results for one address, and give people another way in, such as support, if it happens.

## Installation

Requires Rust 1.99 and Laravel for Rust 0.3. It works on every database Laravel does: PostgreSQL, MySQL, MariaDB and SQLite.

```shell
cargo add email-code-for-laravel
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
            .send(SignInCode { code: challenge.code })
            .await?;
    }

    Ok(Redirect::to("/login/code"))
}
```

The mailable holds the code as the crate's own type, and its view shows it with `{{ code }}`:

```rust
use email_code_for_laravel::Code;
use laravel::mail::Mailable;

#[derive(Mailable)]
#[mail(subject = "Your sign-in code")]
pub struct SignInCode {
    pub code: Code,
}
```

`challenge.code` exists in the clear only here. A `Code` (and a `LinkToken`) can be written into an email but not read back in, so a queued job of your own that holds one doesn't compile. That guards against a code ending up in your queue table by mistake. It can't stop you from copying the text out with `expose()` and storing that yourself.

To send from a worker, queue the email itself with `mail::to(..).queue(..)`. Laravel renders the email first and keeps it encrypted with your application key until a worker sends it.

Then check what the person typed. Spaces, hyphens and lowercase are fine:

```rust
use email_code_for_laravel::{Rejection, Verdict};

pub async fn verify(codes: Inject<EmailCodes>, form: Valid<EnterCode>) -> laravel::Result<Redirect> {
    let email = Email::parse(&form.email).map_err(|error| laravel::abort_with(422, error.to_string()))?;

    match codes.verify_code(&email, &Purpose::sign_in(), &form.code).await? {
        Verdict::Accepted { email, .. } => {
            // `email` is a `VerifiedEmail`, which only the crate makes. Look its account up by
            // `email.as_str()` and pass what you found through
            // `email.matching(found, |user| &user.email)`, which keeps the row only when its
            // address is the same bytes, since a database may return a row it only treats as
            // equal. Then log them in, or create
            // the account when there is none.
            Ok(Redirect::to("/dashboard"))
        }
        Verdict::Rejected(reason) => {
            tracing::info!(?reason, "sign-in code rejected");
            Err(laravel::abort_with(422, Rejection::MESSAGE))
        }
    }
}
```

Call `verify_code` outside any database transaction of your own. Inside one, such as a `db::transaction` closure or a middleware that wraps the request in a transaction, it returns an error and checks nothing. [Configuration](#configuration) says how to change that.

`email` in an accepted verdict is a `VerifiedEmail`, a type only `verify_code` and `verify_link` make. If the function that signs a person in takes a `&VerifiedEmail`, it can't be called with an address that was only typed into a form.

## Magic links

Set `EMAIL_CODE_LINKS=true` and each challenge also carries `challenge.link`, a token to put in a URL of your own:

```rust
let url = format!("{}/login/link/{}", config.app.url, link.expose());
```

Two rules matter for links:

1. **The `GET` must do nothing.** Mail scanners and browsers open links on their own. Make the linked page show a "Sign in" button that submits a form to the same address, and redeem the link in that `POST`, behind CSRF protection:

   ```rust
   use email_code_for_laravel::{EmailCodes, LinkRoutes, Purpose, Rejection, SubmittedLink, Verdict};

   pub fn routes(route: &mut Router) {
       route.get("/login/link/{token}", show);        // the page with the button
       route.post_link("/login/link/{token}", store); // the only kind of route that redeems
   }

   pub async fn store(link: SubmittedLink, codes: Inject<EmailCodes>) -> laravel::Result<Redirect> {
       match codes.verify_link(&link, &Purpose::sign_in()).await? {
           Verdict::Accepted { email, .. } => Ok(Redirect::to("/dashboard")),
           Verdict::Rejected(_) => Err(laravel::abort_with(422, Rejection::MESSAGE)),
       }
   }
   ```

   `verify_link` takes a `SubmittedLink`, and a handler is only given one as its first argument on a route registered with `post_link`, which registers a `POST` and nothing else. Passing the same handler to `route.get` is a compile error, because `SubmittedLink` can't be read from a request anywhere else. The handler's other arguments are the usual ones.

   Let the `GET` page name the address the link was sent to, with `codes.link_email(&token, &purpose)`, which looks the link up without using it:

   ```rust
   pub async fn show(Params(mut parameters): Params<BTreeMap<String, String>>, codes: Inject<EmailCodes>) -> laravel::Result<Html> {
       let token = parameters.remove("token").unwrap_or_default();
       let email = codes.link_email(&token, &Purpose::sign_in()).await?; // None once it is used, replaced or expired
       // Render "Sign in as {email}?" with the button, or "This link has expired" when it is None.
   }
   ```

   Keep the button visible rather than submitting the form with a script, so the person sees the address before signing in.

   If the token reaches you another way, such as a JSON body, `SubmittedLink::deliberate(&token)` builds one by hand. Nothing checks the request then, so keeping `GET` requests away from that code is up to you.
2. **Decide what the first use closes.** By default, using the link closes the code and the other way round. Mail apps often open the link in a different browser than the one waiting for the code; set `EMAIL_CODE_EACH_SECRET_ONCE=true` to let the code and the link each work once, so the waiting browser can still sign in.

Because the token is in the URL, set `Referrer-Policy: no-referrer` (or `same-origin`) on the page, and keep the path out of your access logs if you can.

## Other purposes

Use a purpose of your own to confirm something sensitive by email. A code issued for one purpose is designed not to be accepted for another:

```rust
const DELETING: Purpose = Purpose::from_static("delete-account"); // a misnamed purpose here is a compile error

codes.issue(&email, &DELETING).await?;
```

`Purpose::new(..)` makes one from a name that is only known when the application runs.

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
| `EMAIL_CODE_WRONG_CODES_PER_DAY` | `25` | Wrong codes one address may get per day across all its challenges (`0` turns it off; it and `EMAIL_CODE_SENDS_PER_HOUR` can't both be `0`) |
| `EMAIL_CODE_TRANSACTION_ATTEMPTS` | `5` | Times a redeem or send transaction is run if the database aborts it for a deadlock |
| `EMAIL_CODE_JOIN_TRANSACTIONS` | `false` | Let `verify_code` run inside a transaction you opened, instead of returning an error |
| `EMAIL_CODE_PRUNE` | `true` | Schedule `email-code:purge` hourly |
| `EMAIL_CODE_CONNECTION` | unset | Database connection that holds `email_code_challenges`; every method and `email-code:purge` run there. Unset, they run on the default connection where you call them |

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

`Limits` does the same for the time to live, the send limits and the daily wrong-code limit:

```rust
use email_code_for_laravel::Limits;

const LIMITS: Limits = Limits {
    ttl: 300,
    wrong_codes_per_day: 10,
    ..Limits::DEFAULT
}
.checked(); // turning both the hourly and the daily limit off here would be a compile error

// settings.clone().with_rules(RULES).with_limits(LIMITS)
```

A purpose can have settings of its own. Set them once, and sending and checking both use them for that purpose:

```rust
const DELETING: Purpose = Purpose::from_static("delete-account");

Application::configure()
    .with_config(|config| {
        let deleting = config.section_mut::<EmailCodeConfig>().purpose(DELETING);
        deleting.rules = Some(RULES);
        deleting.limits = Some(LIMITS);
    })
```

`rules`, `limits`, `links` and `each_secret_once` can be set this way, and whatever is left unset is the application's. The check at startup covers every purpose. `EmailCodes::config()` returns the application's settings, and `.for_purpose(&DELETING)` on them gives the ones in force for a purpose.

`EmailCodes` runs its queries on whichever connection is the default where you call it, so it follows `db::using_connection(..)`. Call `verify_code` outside a database transaction of your own: inside one it returns an error and checks nothing. If your application wraps every request in a transaction that still commits after a rejected code, set `EMAIL_CODE_JOIN_TRANSACTIONS=true` and the check joins it. A wrong code is then counted only when that transaction commits.

## What you still need to do

- **Rate-limit the two endpoints by IP address** with the framework's `Throttle` middleware. The crate limits per address and per code; only you can see the client.
- **Trim the email.** Say what the code is for, that it expires, and that nobody from your service will ask for it. Don't put the code in the subject line if you send links too.
- **Regenerate the session** when you log the person in, and check that your login path does.
- **Keep `APP_KEY` secret and stable.** Rotating it invalidates the codes in flight, which only costs people a new email.
- **Treat the stored email as personal data.** `email_code_challenges` holds each address that asked for a code, until the challenge expires and the next hourly purge runs. Keep `email-code:purge` scheduled.

## Security

Please report vulnerabilities privately. See [SECURITY.md](SECURITY.md).

## Changelog

[CHANGELOG.md](CHANGELOG.md) lists what each release changed and how to upgrade.

## Credits

Maintained by [Enigma Byte LLC](https://enigmabyte.dev).

The design follows [pushery/email-magic-link-for-laravel](https://github.com/pushery/email-magic-link-for-laravel), a PHP package (MIT, © 2026 Pushery). No code is shared; see [NOTICE](NOTICE).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you say otherwise, any contribution you submit for inclusion is dual licensed the same way, without additional terms.
