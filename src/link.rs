//! A magic-link token as a handler receives it, and the rule that only a `POST` may deliver one.

use std::collections::BTreeMap;
use std::fmt;

use laravel::axum::extract::{FromRequest, FromRequestParts};
use laravel::axum::http::Method;
use laravel::axum::http::request::Parts;
use laravel::http::IntoResponse;
use laravel::routing::{Params, Route, Router};
use zeroize::Zeroizing;

/// The route parameter that carries the token.
const PARAMETER: &str = "{token}";

/// A magic-link token that a person submitted on purpose, ready for
/// [`EmailCodes::verify_link`](crate::EmailCodes::verify_link).
///
/// Mail scanners and browsers follow the links in an email on their own, with a `GET`, and would
/// spend the link before the person saw it. So this is not something a handler can ask for on
/// any route: it only arrives as the first argument of a handler registered with
/// [`LinkRoutes::post_link`], which registers a `POST` and nothing else.
///
/// ```
/// use email_code_for_laravel::{EmailCodes, LinkRoutes, Purpose, SubmittedLink};
/// use laravel::container::Inject;
/// use laravel::routing::Router;
///
/// async fn store(link: SubmittedLink, codes: Inject<EmailCodes>) -> laravel::Result<&'static str> {
///     Ok(if codes.verify_link(&link, &Purpose::sign_in()).await?.is_accepted() { "Signed in" } else { "Try again" })
/// }
///
/// pub fn routes(route: &mut Router) {
///     route.post_link("/login/link/{token}", store);
/// }
/// ```
///
/// Registering the same handler for a `GET` doesn't compile:
///
/// ```compile_fail,E0277
/// use email_code_for_laravel::{EmailCodes, Purpose, SubmittedLink};
/// use laravel::container::Inject;
/// use laravel::routing::Router;
///
/// async fn store(link: SubmittedLink, codes: Inject<EmailCodes>) -> laravel::Result<&'static str> {
///     Ok(if codes.verify_link(&link, &Purpose::sign_in()).await?.is_accepted() { "Signed in" } else { "Try again" })
/// }
///
/// pub fn routes(route: &mut Router) {
///     route.get("/login/link/{token}", store);
/// }
/// ```
///
/// Its `Debug` output hides the token.
#[derive(Clone)]
pub struct SubmittedLink(Zeroizing<String>);

impl SubmittedLink {
    /// A token that reached you some other way than a link route's `{token}` parameter, such as
    /// a field of a JSON body.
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

/// Reads the token for [`LinkRoutes::post_link`]. It stays private, so no other route can take a
/// [`SubmittedLink`] out of a request.
struct Posted(SubmittedLink);

impl<S: Send + Sync> FromRequestParts<S> for Posted {
    type Rejection = laravel::Error;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        // `post_link` registers nothing but a `POST`. This holds even if that ever changes.
        if parts.method != Method::POST {
            return Err(laravel::abort(405));
        }

        let Params(mut parameters) = Params::<BTreeMap<String, String>>::from_request_parts(parts, state).await?;
        let token = parameters
            .remove("token")
            .ok_or_else(|| laravel::abort_with(500, "a link route lost its `{token}` parameter"))?;

        Ok(Self(SubmittedLink(Zeroizing::new(token))))
    }
}

/// A function that can redeem a magic link: an async function whose first argument is a
/// [`SubmittedLink`] and whose other arguments are extractors, as in any handler.
#[diagnostic::on_unimplemented(
    message = "this function can't redeem magic links",
    label = "not a link handler",
    note = "its first argument must be a `SubmittedLink`, and the rest must make up an ordinary handler"
)]
pub trait LinkHandler<T>: Clone + Send + Sync + 'static {
    #[doc(hidden)]
    fn register<'r>(self, route: &'r mut Router, uri: &str) -> &'r mut Route;
}

impl<F, Fut> LinkHandler<()> for F
where
    F: FnOnce(SubmittedLink) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output: IntoResponse> + Send,
{
    fn register<'r>(self, route: &'r mut Router, uri: &str) -> &'r mut Route {
        route.post(uri, move |Posted(link): Posted| self(link))
    }
}

macro_rules! link_handler {
    ($($part:ident: $Part:ident),* ; $last:ident: $Last:ident) => {
        impl<F, Fut, M, $($Part,)* $Last> LinkHandler<(M, $($Part,)* $Last)> for F
        where
            F: FnOnce(SubmittedLink, $($Part,)* $Last) -> Fut + Clone + Send + Sync + 'static,
            Fut: Future<Output: IntoResponse> + Send,
            $($Part: FromRequestParts<()> + Send + 'static,)*
            $Last: FromRequest<(), M> + Send + 'static,
            M: 'static,
        {
            fn register<'r>(self, route: &'r mut Router, uri: &str) -> &'r mut Route {
                route.post(uri, move |Posted(link): Posted, $($part: $Part,)* $last: $Last| {
                    self(link, $($part,)* $last)
                })
            }
        }
    };
}

link_handler!(; a1: A1);
link_handler!(a1: A1; a2: A2);
link_handler!(a1: A1, a2: A2; a3: A3);
link_handler!(a1: A1, a2: A2, a3: A3; a4: A4);
link_handler!(a1: A1, a2: A2, a3: A3, a4: A4; a5: A5);
link_handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5; a6: A6);
link_handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6; a7: A7);
link_handler!(a1: A1, a2: A2, a3: A3, a4: A4, a5: A5, a6: A6, a7: A7; a8: A8);

/// Adds [`post_link`](LinkRoutes::post_link) to the router.
pub trait LinkRoutes {
    /// Registers the `POST` that redeems a magic link. `uri` names the token as `{token}`, and
    /// the handler's first argument is the [`SubmittedLink`].
    ///
    /// This is the only way a handler is given one, so a link can't be redeemed by the `GET` the
    /// email points to. Serve that `GET` yourself, with a page whose button posts to this route.
    ///
    /// # Panics
    ///
    /// Panics while the application starts if `uri` has no `{token}` parameter.
    #[track_caller]
    fn post_link<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: LinkHandler<T>;
}

impl LinkRoutes for Router {
    #[track_caller]
    fn post_link<H, T>(&mut self, uri: &str, handler: H) -> &mut Route
    where
        H: LinkHandler<T>,
    {
        assert!(
            uri.contains(PARAMETER),
            "a link route needs a `{PARAMETER}` parameter, and `{uri}` has none"
        );

        handler.register(self, uri)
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
