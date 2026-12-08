//! Properties of the check that refuses guessable codes.

use email_code_for_laravel::{DEFAULT_ALPHABET, InsecurePolicy, MAXIMUM_TTL, MINIMUM_SAFETY_FACTOR, Policy};
use proptest::prelude::*;

fn alphabet() -> impl Strategy<Value = String> {
    prop::sample::subsequence(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789".chars().collect::<Vec<_>>(),
        2..=36,
    )
    .prop_shuffle()
    .prop_map(|characters| characters.into_iter().collect())
}

proptest! {
    /// A policy passes exactly when a guesser with every allowed attempt has at most a one in a
    /// million chance, and a refusal names the shortest length that would pass.
    #[test]
    fn a_policy_passes_exactly_when_its_codes_cannot_be_guessed(
        alphabet in alphabet(),
        code_length in 1_usize..=20,
        max_attempts in 1_u32..=50,
    ) {
        let policy = Policy { alphabet: alphabet.clone(), code_length, max_attempts, ..Policy::default() };
        let required = MINIMUM_SAFETY_FACTOR * u128::from(max_attempts);
        let keyspace = |length: usize| (alphabet.len() as u128).pow(u32::try_from(length).unwrap());

        match policy.validate() {
            Ok(()) => prop_assert!(keyspace(code_length) >= required),
            Err(InsecurePolicy::Guessable { needed, .. }) => {
                prop_assert!(keyspace(code_length) < required);
                prop_assert!(keyspace(needed) >= required);
                prop_assert!(keyspace(needed - 1) < required);
                let longer = Policy { code_length: needed, ..policy };
                prop_assert!(longer.validate().is_ok());
            }
            Err(other) => prop_assert!(false, "unexpected refusal: {other}"),
        }
    }

    #[test]
    fn alphabets_with_repeats_or_other_characters_are_refused(alphabet in "[A-Za-z0-9 _-]{2,40}") {
        let bytes = alphabet.as_bytes();
        let clean = bytes.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit());
        let distinct = bytes.iter().enumerate().all(|(index, c)| !bytes[..index].contains(c));
        let outcome = Policy { alphabet: alphabet.clone(), code_length: 64, ..Policy::default() }.validate();

        match outcome {
            Ok(()) => prop_assert!(clean && distinct),
            Err(InsecurePolicy::AlphabetCharacters) => prop_assert!(!clean),
            Err(InsecurePolicy::AlphabetRepeats) => prop_assert!(clean && !distinct),
            Err(other) => prop_assert!(false, "unexpected refusal: {other}"),
        }
    }
}

#[test]
fn the_defaults_pass_with_room_to_spare() {
    let policy = Policy::default();

    assert_eq!(policy.validate(), Ok(()));
    assert_eq!(policy.alphabet, DEFAULT_ALPHABET);
    // 31^6 codes over 5 attempts: about 1 in 177 million.
    assert!(31_u128.pow(6) / 5 > 100 * MINIMUM_SAFETY_FACTOR);
}

#[test]
fn a_six_digit_numeric_code_is_refused() {
    let policy = Policy {
        alphabet: "0123456789".to_owned(),
        ..Policy::default()
    };

    assert_eq!(
        policy.validate(),
        Err(InsecurePolicy::Guessable {
            length: 6,
            alphabet: 10,
            attempts: 5,
            needed: 7
        })
    );
}

#[test]
fn settings_that_could_never_work_are_refused() {
    let refusal = |policy: Policy| policy.validate().unwrap_err();
    let mut no_sends = Policy::default();
    no_sends.resend.max_sends = 0;

    assert_eq!(
        refusal(Policy {
            alphabet: "A".to_owned(),
            ..Policy::default()
        }),
        InsecurePolicy::AlphabetTooSmall
    );
    assert_eq!(
        refusal(Policy {
            code_length: 0,
            ..Policy::default()
        }),
        InsecurePolicy::CodeLength
    );
    assert_eq!(
        refusal(Policy {
            code_length: 65,
            ..Policy::default()
        }),
        InsecurePolicy::CodeLength
    );
    assert_eq!(
        refusal(Policy {
            ttl: 0,
            ..Policy::default()
        }),
        InsecurePolicy::Ttl
    );
    assert_eq!(
        refusal(Policy {
            ttl: MAXIMUM_TTL + 1,
            ..Policy::default()
        }),
        InsecurePolicy::Ttl
    );
    assert_eq!(
        refusal(Policy {
            max_attempts: 0,
            ..Policy::default()
        }),
        InsecurePolicy::Attempts
    );
    assert_eq!(refusal(no_sends), InsecurePolicy::Resend);
}
