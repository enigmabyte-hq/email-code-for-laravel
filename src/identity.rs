//! Who a challenge is for and what it lets them do.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Deserialize, Deserializer, Visitor};
use serde::{Serialize, Serializer};

/// An email address in the one form the crate compares and stores: ASCII, lowercase, with an
/// international domain written in its `xn--` form, as the mailer writes it. `bob@münchen.de` is
/// stored as `bob@xn--mnchen-3ya.de`.
///
/// Text becomes an address through [`Email::parse`], and `str::parse`, `TryFrom` and
/// `Deserialize` all go through it, so an `Email` read from a form, a session or a job was parsed
/// again on the way in:
///
/// ```
/// use email_code_for_laravel::Email;
///
/// let typed: Email = " Bob@Example.com ".parse()?;
/// let stored: Email = serde_json::from_str(&serde_json::to_string(&typed).unwrap()).unwrap();
///
/// assert_eq!(stored.as_str(), "bob@example.com");
/// assert!(serde_json::from_str::<Email>("\"not an address\"").is_err());
/// # Ok::<(), email_code_for_laravel::InvalidEmail>(())
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Email(String);

/// The input wasn't usable as an email address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("that is not a usable email address")]
pub struct InvalidEmail;

/// The characters a local part may hold besides letters and digits, with dots between them.
const LOCAL_PUNCTUATION: &[u8] = b"!#$%&'*+/=?^_`{|}~-";

impl Email {
    /// Normalises an address: one `@`, a local part of ASCII letters, digits and
    /// `` !#$%&'*+/=?^_`{|}~- `` with single dots between them (at most 64 bytes), and a domain
    /// that IDNA can write in ASCII. Both parts are lowercased and the whole is at most 254 bytes.
    ///
    /// Quoted local parts and local parts with other characters are refused. This checks shape
    /// only; whether mail arrives is what the code shows.
    pub fn parse(input: &str) -> Result<Self, InvalidEmail> {
        let (local, domain) = input.trim().split_once('@').ok_or(InvalidEmail)?;
        let local_fits = (1..=64).contains(&local.len())
            && local.split('.').all(|atom| {
                !atom.is_empty()
                    && atom
                        .bytes()
                        .all(|c| c.is_ascii_alphanumeric() || LOCAL_PUNCTUATION.contains(&c))
            });
        if !local_fits {
            return Err(InvalidEmail);
        }

        // Strict IDNA also refuses empty labels, so an empty domain or one ending in a dot.
        let domain = idna::domain_to_ascii_strict(domain).map_err(|_| InvalidEmail)?;

        let email = format!("{}@{domain}", local.to_ascii_lowercase());
        if email.len() > 254 {
            return Err(InvalidEmail);
        }

        Ok(Self(email))
    }

    /// The normalised address.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `stored` is this address byte for byte. A database may find a row for an address
    /// that its collation only treats as equal, so check the row an account lookup returns:
    ///
    /// ```
    /// use email_code_for_laravel::Email;
    ///
    /// let email = Email::parse("bob@example.com")?;
    ///
    /// assert!(email.is_exactly("bob@example.com"));
    /// assert!(!email.is_exactly("bob@exámple.com"));
    /// assert!(!email.is_exactly("Bob@example.com"));
    /// # Ok::<(), email_code_for_laravel::InvalidEmail>(())
    /// ```
    #[must_use]
    pub fn is_exactly(&self, stored: &str) -> bool {
        self.0 == stored
    }

    /// The row an account lookup found, when the address stored on it is exactly this one, and
    /// `None` when there was no row or the database matched one it only treats as equal:
    ///
    /// ```
    /// use email_code_for_laravel::Email;
    ///
    /// struct User {
    ///     email: String,
    /// }
    ///
    /// let email = Email::parse("bob@example.com")?;
    /// let found = Some(User { email: "bob@exámple.com".to_owned() });
    ///
    /// assert!(email.matching(found, |user| &user.email).is_none());
    /// # Ok::<(), email_code_for_laravel::InvalidEmail>(())
    /// ```
    #[must_use]
    pub fn matching<T>(&self, found: Option<T>, stored: impl FnOnce(&T) -> &str) -> Option<T> {
        found.filter(|row| self.is_exactly(stored(row)))
    }
}

impl FromStr for Email {
    type Err = InvalidEmail;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        Self::parse(input)
    }
}

impl TryFrom<&str> for Email {
    type Error = InvalidEmail;

    fn try_from(input: &str) -> Result<Self, Self::Error> {
        Self::parse(input)
    }
}

impl TryFrom<String> for Email {
    type Error = InvalidEmail;

    fn try_from(input: String) -> Result<Self, Self::Error> {
        Self::parse(&input)
    }
}

impl AsRef<str> for Email {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Serialize for Email {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Email {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Parsed;

        impl Visitor<'_> for Parsed {
            type Value = Email;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an email address")
            }

            fn visit_str<E: de::Error>(self, input: &str) -> Result<Email, E> {
                Email::parse(input).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(Parsed)
    }
}

impl fmt::Display for Email {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An address whose owner redeemed a code or link sent to it. Only
/// [`verify_code`](crate::EmailCodes::verify_code) and
/// [`verify_link`](crate::EmailCodes::verify_link) make one, inside
/// [`Verdict::Accepted`](crate::Verdict::Accepted).
///
/// Take it as the argument of the function that signs a person in, and that function can only be
/// called with an address that was checked:
///
/// ```
/// use email_code_for_laravel::{Email, EmailCodes, Purpose, Verdict, VerifiedEmail};
///
/// async fn sign_in(email: &VerifiedEmail) -> laravel::Result<()> {
///     // Find or create the account for `email.as_str()` and start the session.
///     Ok(())
/// }
///
/// async fn verify(codes: &EmailCodes, email: &Email, typed: &str) -> laravel::Result<()> {
///     if let Verdict::Accepted { email, .. } = codes.verify_code(email, &Purpose::sign_in(), typed).await? {
///         sign_in(&email).await?;
///     }
///     Ok(())
/// }
/// ```
///
/// An address that was only parsed is not accepted there:
///
/// ```compile_fail,E0308
/// use email_code_for_laravel::{Email, VerifiedEmail};
///
/// async fn sign_in(email: &VerifiedEmail) -> laravel::Result<()> {
///     Ok(())
/// }
///
/// async fn verify(email: &Email) -> laravel::Result<()> {
///     sign_in(email).await
/// }
/// ```
///
/// And an application can't make one from an address itself:
///
/// ```compile_fail,E0423
/// use email_code_for_laravel::{Email, VerifiedEmail};
///
/// fn verified(email: Email) -> VerifiedEmail {
///     VerifiedEmail(email)
/// }
/// ```
///
/// Nor read one back from a session, a job or a request, where anyone could have written it:
///
/// ```compile_fail,E0277
/// use email_code_for_laravel::VerifiedEmail;
///
/// fn remembered(json: &str) -> Option<VerifiedEmail> {
///     serde_json::from_str(json).ok()
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VerifiedEmail(Email);

impl VerifiedEmail {
    pub(crate) fn new(email: Email) -> Self {
        Self(email)
    }

    /// The normalised address.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Whether `stored` is this address byte for byte, as [`Email::is_exactly`].
    #[must_use]
    pub fn is_exactly(&self, stored: &str) -> bool {
        self.0.is_exactly(stored)
    }

    /// The row an account lookup found, when the address stored on it is exactly this one, as
    /// [`Email::matching`].
    #[must_use]
    pub fn matching<T>(&self, found: Option<T>, stored: impl FnOnce(&T) -> &str) -> Option<T> {
        self.0.matching(found, stored)
    }

    /// The address.
    #[must_use]
    pub fn email(&self) -> &Email {
        &self.0
    }

    /// The address, without the record that it was verified.
    #[must_use]
    pub fn into_email(self) -> Email {
        self.0
    }
}

impl fmt::Display for VerifiedEmail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl PartialEq<Email> for VerifiedEmail {
    fn eq(&self, other: &Email) -> bool {
        self.0 == *other
    }
}

impl PartialEq<VerifiedEmail> for Email {
    fn eq(&self, other: &VerifiedEmail) -> bool {
        *self == other.0
    }
}

/// What redeeming a challenge allows, such as signing in or confirming an account deletion. A code
/// sent for one purpose is never accepted for another.
///
/// A purpose is a name fixed in the source. The send and wrong-code limits are counted for each
/// address and purpose, so an application has as many of those counts per address as it has
/// purposes. A name put together while the application runs is not accepted:
///
/// ```compile_fail
/// use email_code_for_laravel::Purpose;
///
/// fn confirming(order: u64) -> Purpose {
///     Purpose::from_static(&format!("confirm-order-{order}"))
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Purpose(&'static str);

impl Purpose {
    /// Signing in.
    #[must_use]
    pub const fn sign_in() -> Self {
        Self::from_static("sign-in")
    }

    /// A purpose of your own, such as `delete-account`. In a `const` a misnamed one is a compile
    /// error:
    ///
    /// ```
    /// use email_code_for_laravel::Purpose;
    ///
    /// const DELETING: Purpose = Purpose::from_static("delete-account");
    /// ```
    ///
    /// ```compile_fail
    /// use email_code_for_laravel::Purpose;
    ///
    /// const DELETING: Purpose = Purpose::from_static("Delete Account");
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the name isn't 1 to 64 lowercase ASCII letters, digits, hyphens or underscores.
    #[must_use]
    pub const fn from_static(name: &'static str) -> Self {
        assert!(
            Self::shaped(name),
            "a purpose is 1 to 64 lowercase ASCII letters, digits, hyphens or underscores"
        );

        Self(name)
    }

    /// The purpose's name.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        self.0
    }

    const fn shaped(name: &str) -> bool {
        let name = name.as_bytes();
        if name.is_empty() || name.len() > 64 {
            return false;
        }

        let mut index = 0;
        while index < name.len() {
            let c = name[index];
            if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_') {
                return false;
            }
            index += 1;
        }

        true
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn addresses_are_trimmed_and_lowercased() {
        let email = Email::parse("  Ada@Example.TEST \n").unwrap();

        assert_eq!(email.as_str(), "ada@example.test");
        assert_eq!(email.to_string(), "ada@example.test");
    }

    #[test]
    fn input_that_is_not_shaped_like_an_address_is_refused() {
        for input in [
            "",
            "ada",
            "@example.test",
            "ada@",
            "@",
            "ada@example@test",
            "a da@example.test",
            "ada@exam ple.test",
            "ada@example.test\u{0}",
            "ada\t@example.test",
            "ada\u{a0}@example.test",
            "ada\u{7}@example.test",
            "josé@example.test",
            "ada(comment)@example.test",
            "\"ada\"@example.test",
            "ada<grace@example.test",
            "ada,grace@example.test",
            ".ada@example.test",
            "ada.@example.test",
            "a..da@example.test",
            "ada@example.test.",
            "ada@.",
            "ada@example..test",
            "ada@exa_mple.test",
            "ada@-example.test",
        ] {
            assert_eq!(Email::parse(input), Err(InvalidEmail), "{input:?}");
        }
    }

    #[test]
    fn international_domains_are_written_in_ascii() {
        let email = Email::parse("Bob@MÜNCHEN.de").unwrap();

        assert_eq!(email.as_str(), "bob@xn--mnchen-3ya.de");
        assert_eq!(Email::parse("bob@xn--mnchen-3ya.de"), Ok(email));
        assert_eq!(
            Email::parse("bob@ｅｘａｍｐｌｅ.test").unwrap().as_str(),
            "bob@example.test"
        );
        assert_ne!(Email::parse("bob@münchen.de"), Email::parse("bob@munchen.de"));
    }

    #[test]
    fn an_address_may_be_254_bytes_with_a_64_byte_local_part() {
        let address = |last: usize| {
            format!(
                "{}@{}.{}.{}.test",
                "a".repeat(64),
                "b".repeat(61),
                "c".repeat(61),
                "d".repeat(last)
            )
        };

        assert_eq!(Email::parse(&address(60)).unwrap().as_str().len(), 254);
        assert_eq!(Email::parse(&address(61)), Err(InvalidEmail));
        assert!(Email::parse(&format!("{}@example.test", "a".repeat(64))).is_ok());
        assert_eq!(
            Email::parse(&format!("{}@example.test", "a".repeat(65))),
            Err(InvalidEmail)
        );
    }

    #[test]
    #[should_panic(expected = "a purpose is 1 to 64 lowercase ASCII letters")]
    fn a_misnamed_purpose_outside_a_constant_panics() {
        let _ = Purpose::from_static("Delete Account");
    }

    #[test]
    fn purposes_are_short_lowercase_names() {
        const DELETING: Purpose = Purpose::from_static("delete_account-2");
        const SIGNING_IN: Purpose = Purpose::sign_in();

        assert_eq!(SIGNING_IN.as_str(), "sign-in");
        assert_eq!(DELETING.as_str(), "delete_account-2");
        assert_eq!(DELETING, Purpose::from_static("delete_account-2"));
        assert_ne!(DELETING, SIGNING_IN);
    }

    proptest! {
        /// Whatever is typed, a parsed address is already in its normal form, has one `@` with
        /// something on each side, and fits the column.
        #[test]
        fn parsed_addresses_are_normal_and_well_shaped(input in "\\PC{0,40}@?\\PC{0,40}") {
            if let Ok(email) = Email::parse(&input) {
                let (local, domain) = email.as_str().split_once('@').unwrap();
                prop_assert!(!local.is_empty() && !domain.is_empty() && !domain.contains('@'));
                prop_assert!(email.as_str().len() <= 254);
                prop_assert!(email.as_str().bytes().all(|c| c.is_ascii_graphic() && !c.is_ascii_uppercase()));
                prop_assert_eq!(Email::parse(email.as_str()), Ok(email.clone()));
            }
        }

        /// A stored address is exactly this one only when every byte is the same: another case,
        /// an accent, padding or a different address is not.
        #[test]
        fn only_the_same_bytes_are_exactly_the_address(
            local in "[a-z0-9+_-]{1,10}",
            domain in "[a-z0-9]{1,20}\\.[a-z]{2,6}",
            stored in "\\PC{0,30}",
            change in 0_usize..6,
        ) {
            let email = Email::parse(&format!("{local}@{domain}")).unwrap();
            let verified = VerifiedEmail::new(email.clone());
            let same = email.as_str();
            let other = match change {
                0 => same.to_uppercase(),
                1 => format!("{same} "),
                2 => format!(" {same}"),
                3 => same.replacen('@', "\u{301}@", 1),
                4 => format!("{same}\u{200b}"),
                _ => stored,
            };

            prop_assert!(email.is_exactly(same));
            prop_assert!(verified.is_exactly(same));
            prop_assert_eq!(email.is_exactly(&other), other.as_bytes() == same.as_bytes());
            prop_assert_eq!(verified.is_exactly(&other), other.as_bytes() == same.as_bytes());
        }

        /// A lookup's row is kept exactly when its stored address is the same bytes, and no row
        /// stays no row.
        #[test]
        fn a_found_row_is_kept_only_when_its_address_is_exact(
            local in "[a-z0-9+_-]{1,10}",
            domain in "[a-z0-9]{1,20}\\.[a-z]{2,6}",
            stored in prop::option::of(prop_oneof!["\\PC{0,30}", Just(String::new())]),
            same in any::<bool>(),
            id in any::<u32>(),
        ) {
            let email = Email::parse(&format!("{local}@{domain}")).unwrap();
            let verified = VerifiedEmail::new(email.clone());
            let found = stored.map(|other| (id, if same { email.as_str().to_owned() } else { other }));
            let expected = found.clone().filter(|(_, stored)| stored.as_bytes() == email.as_str().as_bytes());

            prop_assert_eq!(email.matching(found.clone(), |(_, stored)| stored), expected.clone());
            prop_assert_eq!(verified.matching(found, |(_, stored)| stored), expected);
        }

        /// Every way of turning text into an address agrees with `parse`, and an address written
        /// out and read back is the same address.
        #[test]
        fn every_conversion_goes_through_parse(input in "\\PC{0,20}@?\\PC{0,20}|[a-zA-Z0-9.]{1,10}@[a-zA-Z0-9]{1,10}\\.[a-z]{2,4}") {
            let parsed = Email::parse(&input);
            let json = serde_json::to_string(&input).unwrap();

            prop_assert_eq!(input.parse::<Email>(), parsed.clone());
            prop_assert_eq!(Email::try_from(input.as_str()), parsed.clone());
            prop_assert_eq!(Email::try_from(input.clone()), parsed.clone());
            prop_assert_eq!(serde_json::from_str::<Email>(&json).ok(), parsed.clone().ok());

            if let Ok(email) = parsed {
                let written = serde_json::to_string(&email).unwrap();
                prop_assert_eq!(&written, &serde_json::to_string(email.as_str()).unwrap());
                prop_assert_eq!(serde_json::from_str::<Email>(&written).unwrap(), email.clone());
                prop_assert_eq!(AsRef::<str>::as_ref(&email), email.as_str());
            }
        }

        /// A name is a purpose exactly when it is 1 to 64 lowercase letters, digits, hyphens or
        /// underscores, and a purpose keeps the name it was given.
        #[test]
        fn only_short_lowercase_names_are_purposes(name in "[a-z0-9_-]{0,70}|[a-zA-Z0-9_ .-]{1,12}|\\PC{0,12}") {
            let shaped = (1..=64).contains(&name.len())
                && name.chars().all(|c| matches!(c, 'a'..='z' | '0'..='9' | '-' | '_'));
            let fixed: &'static str = Box::leak(name.clone().into_boxed_str());
            let purpose = std::panic::catch_unwind(|| Purpose::from_static(fixed));

            prop_assert_eq!(purpose.is_ok(), shaped);
            if shaped {
                prop_assert_eq!(purpose.unwrap().as_str(), name);
            }
        }

        /// Case and surrounding space never make two addresses out of one.
        #[test]
        fn case_and_padding_do_not_change_the_address(local in "[a-z0-9+_-]{1,10}(\\.[a-z0-9+_-]{1,9})?", domain in "[a-z0-9]{1,20}\\.[a-z]{2,6}") {
            let plain = Email::parse(&format!("{local}@{domain}")).unwrap();
            let shouted = Email::parse(&format!("  {}@{} ", local.to_uppercase(), domain.to_uppercase())).unwrap();

            prop_assert_eq!(plain, shouted);
        }
    }
}
