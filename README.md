# email-code-for-laravel

> [!WARNING]
> **Early beta.** This crate is in early beta. It may have issues, and releases may make breaking changes.

[![crates.io](https://img.shields.io/crates/v/email-code-for-laravel.svg)](https://crates.io/crates/email-code-for-laravel)
[![docs.rs](https://img.shields.io/docsrs/email-code-for-laravel)](https://docs.rs/email-code-for-laravel)

Passwordless sign-in for [Laravel for Rust](https://laravel.com/rust): the person types their email address, gets a short code (and, if you turn it on, a magic link), and is signed in.

> [!NOTE]
> This is a package for **Laravel for Rust** (the `laravel-rust` crate, in beta), not for PHP Laravel. Until 1.0 its API may change between minor versions.

```rust
let challenge = match codes.issue(&email, &Purpose::sign_in()).await? {
    Issue::Sent(challenge) => challenge,
    Issue::Throttled(throttled) => return wait(throttled.retry_after()),
};
mail::to(email.as_str()).send(SignInCode { code: challenge.code }).await?;

// Later, when the person types the code:
if let Verdict::Accepted { email, .. } = codes.verify_code(&email, &Purpose::sign_in(), &form.code).await? {
    // Find or create the account for the verified `email` and start the session.
}
```

## What it does

The crate generates codes and links, stores an HMAC-SHA-256 of each one under a key derived from `APP_KEY`, and checks what a visitor submits against it. It ships a service provider, its configuration, the migrations for one table, and a command that prunes old rows.

- A code is 6 characters from 31 by default, valid for 15 minutes, and closed after 5 wrong tries. Each address and purpose has one open challenge; sending a new code closes the previous one.
- Checking and redeeming lock the challenge row (SQLite takes its write lock), and a challenge is redeemed once. A code or link is taken only from the newest challenge sent to its address for the purpose.
- Per address, a new code can be sent after 30 seconds and about 5 times an hour, and after 25 wrong codes in a day across all its challenges, codes are refused until the allowance refills. These counts use Laravel's rate limiter.
- `Email::parse` lowercases the address, writes an international domain in its ASCII `xn--` form, and accepts local parts of ASCII letters, digits and ``!#$%&'*+/=?^_`{|}~-``. `email.is_exactly(&user.email)` compares two addresses byte for byte; on MySQL and MariaDB, a `utf8mb4_bin` email column makes lookups compare the same way.
- `Verdict::Rejected` carries the reason, and `Rejection::MESSAGE` is one message for every reason.
- Changing `APP_KEY` invalidates the codes in flight. `email-code:purge` deletes expired challenges, with their addresses, every hour.

Your application keeps the parts that are specific to it: the pages, the email, finding or creating the account, and starting the session. [What your application does](#what-your-application-does) lists them.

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

Ask for the address and send the code. This handler answers the same way whether or not an account exists:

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

A `Code` (and a `LinkToken`) implements `Serialize` but not `Deserialize`, so it can be a field of a mailable but not of a queued job.

To send from a worker, queue the email itself with `mail::to(..).queue(..)`. Laravel renders the email first and keeps it encrypted with your application key until a worker sends it.

Then check what the person typed. Spaces, hyphens and lowercase are fine:

```rust
use email_code_for_laravel::{Rejection, Verdict};

pub async fn verify(codes: Inject<EmailCodes>, form: Valid<EnterCode>) -> laravel::Result<Redirect> {
    let email = Email::parse(&form.email).map_err(|error| laravel::abort_with(422, error.to_string()))?;

    match codes.verify_code(&email, &Purpose::sign_in(), &form.code).await? {
        Verdict::Accepted { email, .. } => {
            // `email` is a `VerifiedEmail`, which only the crate makes. Look its account up by
            // `email.as_str()` and keep the row only if `email.is_exactly(&user.email)`, since a
            // database may return a row it only treats as equal. Then log them in, or create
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

Call `verify_code` and `verify_link` outside any database transaction of your own. Inside one, such as a `db::transaction` closure or a middleware that wraps the request in a transaction, they return an error and check nothing. [Configuration](#configuration) says how to change that.

`email` in an accepted verdict is a `VerifiedEmail`, a type only `verify_code` and `verify_link` make. If the function that signs a person in takes a `&VerifiedEmail`, it can't be called with an address that was only typed into a form.

## Magic links

Set `EMAIL_CODE_LINKS=true` and each challenge also carries `challenge.link`, a token to put in a URL of your own:

```rust
let url = format!("{}/login/link/{}", config.app.url, link.expose());
```

Mail scanners and browsers open links on their own, so the linked page shows a "Sign in" button that submits a form to the same address, and the link is redeemed in that `POST`:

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

By default, using the link closes the code and the other way round. Mail apps often open the link in a different browser than the one waiting for the code; `EMAIL_CODE_EACH_SECRET_ONCE=true` lets the code and the link each work once, so the waiting browser can still sign in.

## Other purposes

A code is accepted only for the address it was sent to and the purpose it was issued for. Use a purpose of your own to confirm other actions by email:

```rust
const DELETING: Purpose = Purpose::from_static("delete-account"); // a misnamed purpose here is a compile error

codes.issue(&email, &DELETING).await?;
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
| `EMAIL_CODE_WRONG_CODES_PER_DAY` | `25` | Wrong codes one address may get per day across all its challenges (`0` turns it off; it and `EMAIL_CODE_SENDS_PER_HOUR` can't both be `0`) |
| `EMAIL_CODE_TRANSACTION_ATTEMPTS` | `5` | Times a redeem or send transaction is run if the database aborts it for a deadlock |
| `EMAIL_CODE_JOIN_TRANSACTIONS` | `false` | Let `verify_code` and `verify_link` run inside a transaction you opened, instead of returning an error |
| `EMAIL_CODE_PRUNE` | `true` | Schedule `email-code:purge` hourly |

Or set them in code with `config.section_mut::<EmailCodeConfig>()` in `with_config`. Whichever way, the application refuses to start unless the number of possible codes is at least 1,000,000 times `EMAIL_CODE_MAX_ATTEMPTS`, and at least 1,000,000 times the wrong codes the limits allow one address in a day. That is `EMAIL_CODE_WRONG_CODES_PER_DAY`, or 24 times `EMAIL_CODE_SENDS_PER_HOUR` times `EMAIL_CODE_MAX_ATTEMPTS` when that is lower or the daily limit is off.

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
    .with_config(|config, _env| {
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
    .with_config(|config, _env| {
        let deleting = config.section_mut::<EmailCodeConfig>().purpose(DELETING);
        deleting.rules = Some(RULES);
        deleting.limits = Some(LIMITS);
    })
```

`rules`, `limits`, `links` and `each_secret_once` can be set this way, and whatever is left unset is the application's. The check at startup covers every purpose. `EmailCodes::config()` returns the application's settings, and `.for_purpose(&DELETING)` on them gives the ones in force for a purpose.

`EmailCodes` runs its queries on whichever connection is the default where you call it, so it follows `db::using_connection(..)`. With `EMAIL_CODE_JOIN_TRANSACTIONS=true`, `verify_code` and `verify_link` join a transaction you opened: a wrong code is counted, and an accepted code or link used up, only when that transaction commits. `issue` always joins one.

## What your application does

The crate counts sends and wrong codes for each address. The rest is the application's:

- **Limit requests per client.** Put the framework's `Throttle` middleware on the routes that send a code and that check one. The crate's limits are per address, so without it one client can ask for codes for any number of addresses and try codes against each of them.
- **Expect the limits to be used on someone else's address.** They count requests for an address, whoever makes them. Someone who knows a person's address can use up its sends for the hour or its wrong codes for the day, and the person's own requests are then refused until the allowance comes back. Limiting per client slows this down. `Issue::Throttled` and `Rejection::LockedOut` for one address are what to watch for, and support needs another way to let the person in.
- **Register link routes in the `web` group**, where the framework checks that a `POST` comes from your own pages, and put `csrf_field()` in the form with the button.
- **Regenerate the session ID when you sign the person in.** The framework's `auth.login` does; a sign-in of your own calls `session.regenerate()`.
- **Keep the scheduler running.** `email_code_challenges` holds each address that asked for a code until the challenge expires and the next hourly `email-code:purge` deletes it.
- **Write the email.** Say what the code is for and when it expires.

## Security

Please report vulnerabilities privately. See [SECURITY.md](SECURITY.md).

## Changelog

[CHANGELOG.md](CHANGELOG.md) lists what each release changed and how to upgrade.

## Credits

Maintained by [Enigma Byte LLC](https://enigmabyte.dev).

The design follows [pushery/email-magic-link-for-laravel](https://github.com/pushery/email-magic-link-for-laravel), a PHP package (MIT, © 2026 Pushery). No code is shared; see [NOTICE](NOTICE).

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT), at your option. Unless you say otherwise, any contribution you submit for inclusion is dual licensed the same way, without additional terms.
