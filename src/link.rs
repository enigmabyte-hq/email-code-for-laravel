//! A magic-link token as a handler receives it, and the rule that only a `POST` may deliver one.

use std::collections::BTreeMap;
use std::fmt;

use laravel::axum::extract::FromRequestParts;
use laravel::axum::http::Method;
use laravel::axum::http::request::Parts;
use laravel::routing::Params;
use zeroize::Zeroizing;

/// A magic-link token that a person submitted on purpose, ready for
/// [`EmailCodes::verify_link`](crate::EmailCodes::verify_link).
///
/// As a handler argument it reads the route's `{token}` parameter, and only when the request is
/// a `POST`. Mail scanners and browsers follow the links in an email on their own, with a `GET`,
/// and would spend the link before the person saw it. On any other method the handler isn't
/// called and the response is a `405`, so a route registered with `get` by mistake fails on its
/// first request instead of quietly redeeming links.
///
/// ```
/// use email_code_for_laravel::{EmailCodes, SubmittedLink};
/// use laravel::container::Inject;
/// use laravel::routing::Router;
///
/// async fn store(codes: Inject<EmailCodes>, link: SubmittedLink) -> laravel::Result<&'static str> {
///     Ok(if codes.verify_link(&link).await?.is_accepted() { "Signed in" } else { "Try again" })
/// }
///
/// pub fn routes(route: &mut Router) {
///     route.post("/login/link/{token}", store);
/// }
/// ```
///
/// Its `Debug` output hides the token.
#[derive(Clone)]
pub struct SubmittedLink(Zeroizing<String>);

impl SubmittedLink {
    /// A token that reached you some other way than a route's `{token}` parameter, such as a
    /// field of a JSON body.
    ///
    /// Nothing checks the request here, so you vouch for it: the person asked for this just now,
    /// and no `GET`, link preview or mail scanner can reach the code that calls this.
    #[must_use]
    pub fn deliberate(token: &str) -> Self {
        Self(Zeroizing::new(token.to_owned()))
    }

    pub(crate) fn token(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SubmittedLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SubmittedLink(redacted)")
    }
}

impl<S: Send + Sync> FromRequestParts<S> for SubmittedLink {
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        if parts.method != Method::POST {
            return Err(laravel::abort_with(
                405,
                format!("a magic link is redeemed by POST, not {}", parts.method),
            ));
        }

        let Params(mut parameters) = Params::<BTreeMap<String, String>>::from_request_parts(parts, state).await?;
        let token = parameters.remove("token").ok_or_else(|| {
            laravel::abort_with(500, "`SubmittedLink` needs a `{token}` parameter in the route's URI")
        })?;

        Ok(Self(Zeroizing::new(token)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_the_token() {
        let link = SubmittedLink::deliberate(&laravel::str::random(43));

        assert_eq!(format!("{link:?}"), "SubmittedLink(redacted)");
    }
}
