# Security policy

This crate signs people in, so a flaw in it is a flaw in every application that uses it. Reports are welcome and taken seriously.

## Reporting a vulnerability

**Please do not open a public issue or pull request for a security problem.**

Report it privately through GitHub: open the repository's **Security** tab and choose **Report a vulnerability** ([direct link](https://github.com/enigmabyte-hq/email-code-for-laravel/security/advisories/new)). Only the maintainers can see the report.

A useful report says:

- which version or commit you looked at,
- what an attacker can do and what they need to do it,
- steps or a small test that shows it.

## What to expect

- An acknowledgement within 3 working days.
- A first assessment within 7 days, with what we plan to do.
- A fix and a published advisory as soon as a fix is ready. We will agree the disclosure date with you and credit you in the advisory unless you would rather not be named.

## Supported versions

Until 1.0, only the latest released version gets security fixes.

## In scope

- Redeeming a code or link without having received it, more than once, after it expired, or for another address or purpose.
- Getting more guesses at a code than the configured limit, including by racing requests.
- Recovering a code, a link token or the hashing key from what the crate stores, logs or returns.
- Getting around the resend limits.
- A configuration the crate accepts although it makes codes guessable.

## Out of scope

- The security of the mailbox the code is sent to. Whoever can read the email can sign in; that is what email sign-in means.
- What the host application does around the crate: rate limiting by IP address, session handling, the content of the email, the pages it shows.
- Vulnerabilities in Laravel for Rust or other dependencies, which belong with their maintainers (tell us too if it affects this crate).
