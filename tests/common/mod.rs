//! A reference model of the challenge lifecycle, and a runner that plays the same random steps
//! against the model and a real engine and fails on the first step where they disagree.
//!
//! The model is written for clarity, not speed, and shares no logic with the crate: it restates
//! the rules from the README in the plainest way it can.

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fmt::Debug;

use email_code_for_laravel::{
    Code, Email, Engine, Hasher, Issue, LinkToken, Policy, Purpose, Redemption, Rejection, ResendPolicy, Store, Verdict,
};
use proptest::prelude::*;

pub const START: i64 = 1_700_000_000;
const EMAILS: [&str; 2] = ["ada@example.test", "grace@example.test"];
const PURPOSES: [&str; 2] = ["sign-in", "delete-account"];

/// An address and purpose, as indexes into the lists above.
type Slot = (usize, usize);

#[derive(Clone, Debug)]
pub enum Step {
    Issue(Slot),
    /// Type the code from the newest email.
    RightCode(Slot),
    /// Type a code that differs from the newest email's in one character.
    WrongCode(Slot),
    /// Type something that isn't shaped like a code.
    Gibberish(Slot),
    /// Type the code from an earlier email.
    OlderCode(Slot),
    /// Type the newest code sent to `from`, as if it were for `at`.
    SomeoneElsesCode {
        at: Slot,
        from: Slot,
    },
    /// Open the newest email's link.
    RightLink(Slot),
    /// Open the link from an earlier email.
    OlderLink(Slot),
    /// Open a link that was never issued.
    UnknownLink,
    Wait(i64),
    Purge,
}

fn slot() -> impl Strategy<Value = Slot> {
    (0..EMAILS.len(), 0..PURPOSES.len())
}

pub fn steps() -> impl Strategy<Value = Vec<Step>> {
    let step = prop_oneof![
        4 => slot().prop_map(Step::Issue),
        3 => slot().prop_map(Step::RightCode),
        4 => slot().prop_map(Step::WrongCode),
        1 => slot().prop_map(Step::Gibberish),
        1 => slot().prop_map(Step::OlderCode),
        1 => (slot(), slot()).prop_map(|(at, from)| Step::SomeoneElsesCode { at, from }),
        2 => slot().prop_map(Step::RightLink),
        1 => slot().prop_map(Step::OlderLink),
        1 => Just(Step::UnknownLink),
        4 => (0_i64..=400).prop_map(Step::Wait),
        1 => Just(Step::Purge),
    ];

    prop::collection::vec(step, 1..80)
}

pub fn policies() -> impl Strategy<Value = Policy> {
    (
        (2_u32..=4, 60_u32..=600, any::<bool>(), any::<bool>()),
        (0_u32..=20, 1_u32..=3, 0_u32..=120, 100_u32..=900, 1_u32..=4),
    )
        .prop_map(|((max_attempts, ttl, links, each_secret), resend)| Policy {
            max_attempts,
            ttl,
            links,
            redemption: if each_secret {
                Redemption::EachSecret
            } else {
                Redemption::Once
            },
            resend: ResendPolicy {
                cooldown_base: resend.0,
                cooldown_factor: resend.1,
                cooldown_max: resend.2,
                window: resend.3,
                max_sends: resend.4,
            },
            ..Policy::default()
        })
}

pub fn hasher() -> Hasher {
    Hasher::new(&[42; 32]).unwrap()
}

/// What a step did, in terms the model and the engine can be compared on.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Outcome {
    Sent,
    Throttled,
    Accepted(Slot),
    Rejected(Rejection),
    Purged(u64),
    Waited,
}

/// The newest challenge for a slot, as the model understands it.
#[derive(Debug)]
struct Newest {
    code: Code,
    link: Option<LinkToken>,
    created_at: i64,
    expires_at: i64,
    attempts: u32,
    code_open: bool,
    link_open: bool,
}

#[derive(Debug, Default)]
struct Inbox {
    /// When each challenge still on record was sent.
    sent_at: Vec<i64>,
    newest: Option<Newest>,
    older_codes: Vec<Code>,
    older_links: Vec<LinkToken>,
}

#[derive(Debug)]
struct Model {
    policy: Policy,
    now: i64,
    inboxes: BTreeMap<Slot, Inbox>,
}

impl Model {
    fn may_send(&self, slot: Slot) -> bool {
        let resend = &self.policy.resend;
        let Some(inbox) = self.inboxes.get(&slot) else {
            return true;
        };
        let mut recent: Vec<i64> = inbox
            .sent_at
            .iter()
            .copied()
            .filter(|&at| at > self.now - i64::from(resend.window))
            .collect();
        recent.sort_unstable();
        let Some(&last) = recent.last() else { return true };

        let mut cooldown = u64::from(resend.cooldown_base);
        for _ in 1..recent.len() {
            cooldown = (cooldown * u64::from(resend.cooldown_factor)).min(u64::from(resend.cooldown_max));
        }
        let cooldown = cooldown.min(u64::from(resend.cooldown_max));

        recent.len() < resend.max_sends as usize && self.now >= last + i64::try_from(cooldown).unwrap()
    }

    fn sent(&mut self, slot: Slot, code: Code, link: Option<LinkToken>) {
        let (now, ttl) = (self.now, i64::from(self.policy.ttl));
        let inbox = self.inboxes.entry(slot).or_default();

        if let Some(replaced) = inbox.newest.take() {
            inbox.older_codes.push(replaced.code);
            inbox.older_links.extend(replaced.link);
        }
        inbox.sent_at.push(now);
        inbox.newest = Some(Newest {
            code,
            link,
            created_at: now,
            expires_at: now + ttl,
            attempts: 0,
            code_open: true,
            link_open: true,
        });
    }

    fn type_code(&mut self, slot: Slot, typed: Option<&Code>) -> Outcome {
        let (now, max, once) = (
            self.now,
            self.policy.max_attempts,
            self.policy.redemption == Redemption::Once,
        );
        let Some(newest) = self.inboxes.get_mut(&slot).and_then(|inbox| inbox.newest.as_mut()) else {
            return Outcome::Rejected(Rejection::NoChallenge);
        };

        if newest.attempts >= max {
            return Outcome::Rejected(Rejection::LockedOut);
        }
        if !newest.code_open {
            return Outcome::Rejected(Rejection::AlreadyUsed);
        }
        if newest.expires_at <= now {
            return Outcome::Rejected(Rejection::Expired);
        }

        newest.attempts += 1;

        if typed == Some(&newest.code) {
            newest.code_open = false;
            newest.link_open &= !once;
            return Outcome::Accepted(slot);
        }
        if newest.attempts >= max {
            newest.code_open = false;
            newest.link_open = false;
        }

        Outcome::Rejected(Rejection::Wrong)
    }

    fn open_link(&mut self, link: &LinkToken) -> Outcome {
        let (now, once) = (self.now, self.policy.redemption == Redemption::Once);

        for (&slot, inbox) in &mut self.inboxes {
            let Some(newest) = inbox.newest.as_mut() else { continue };
            if newest.link.as_ref() == Some(link) && newest.link_open && newest.expires_at > now {
                newest.link_open = false;
                newest.code_open &= !once;
                return Outcome::Accepted(slot);
            }
        }

        Outcome::Rejected(Rejection::Wrong)
    }

    fn purge(&mut self) -> Outcome {
        let resend = &self.policy.resend;
        let before = self.now - i64::from(resend.window.max(resend.cooldown_max).max(self.policy.ttl));
        let mut purged = 0;

        for inbox in self.inboxes.values_mut() {
            let held = inbox.sent_at.len();
            inbox.sent_at.retain(|&at| at >= before);
            purged += (held - inbox.sent_at.len()) as u64;
            if inbox.newest.as_ref().is_some_and(|newest| newest.created_at < before) {
                inbox.newest = None;
            }
        }

        Outcome::Purged(purged)
    }

    fn newest_code(&self, slot: Slot) -> Option<Code> {
        self.inboxes
            .get(&slot)?
            .newest
            .as_ref()
            .map(|newest| newest.code.clone())
    }
}

fn address(slot: Slot) -> (Email, Purpose) {
    (
        Email::parse(EMAILS[slot.0]).unwrap(),
        Purpose::new(PURPOSES[slot.1]).unwrap(),
    )
}

fn slot_of(email: &Email, purpose: &Purpose) -> Slot {
    (
        EMAILS.iter().position(|known| *known == email.as_str()).unwrap(),
        PURPOSES.iter().position(|known| *known == purpose.as_str()).unwrap(),
    )
}

/// A code one character away from `code`, or a fixed code when there is none to be near.
fn near_miss(code: Option<&Code>, policy: &Policy) -> String {
    let Some(code) = code else { return "AAAAAA".to_owned() };
    let alphabet = policy.alphabet.as_bytes();
    let mut typed = code.expose().as_bytes().to_vec();
    let at = alphabet.iter().position(|&c| c == typed[0]).unwrap();
    typed[0] = alphabet[(at + 1) % alphabet.len()];

    String::from_utf8(typed).unwrap()
}

fn verdict(verdict: Verdict) -> Outcome {
    match verdict {
        Verdict::Accepted { email, purpose } => Outcome::Accepted(slot_of(&email, &purpose)),
        Verdict::Rejected(reason) => Outcome::Rejected(reason),
    }
}

/// Plays `steps` against the engine and the model, starting from an empty store.
#[allow(clippy::too_many_lines)]
pub async fn play<S>(engine: &Engine<S>, steps: &[Step]) -> Result<(), String>
where
    S: Store,
    S::Error: Debug,
{
    let policy = engine.policy().clone();
    let mut model = Model {
        policy: policy.clone(),
        now: START,
        inboxes: BTreeMap::new(),
    };
    let failed = |error| format!("the engine failed: {error:?}");

    for (index, step) in steps.iter().enumerate() {
        let now = model.now;
        let typed_code = async |model: &mut Model, slot: Slot, typed: String| {
            let (email, purpose) = address(slot);
            let actual = verdict(
                engine
                    .verify_code(&email, &purpose, &typed, now)
                    .await
                    .map_err(failed)?,
            );

            Ok::<_, String>((
                model.type_code(slot, Code::from_input(&typed, &policy).as_ref()),
                actual,
            ))
        };
        let opened_link = async |model: &mut Model, token: String| {
            let actual = verdict(engine.verify_link(&token, now).await.map_err(failed)?);
            let expected = LinkToken::from_input(&token)
                .map_or(Outcome::Rejected(Rejection::Wrong), |link| model.open_link(&link));

            Ok::<_, String>((expected, actual))
        };

        let (expected, actual) = match step {
            Step::Issue(slot) => {
                let (email, purpose) = address(*slot);
                let expected = if model.may_send(*slot) {
                    Outcome::Sent
                } else {
                    Outcome::Throttled
                };
                let actual = match engine.issue(&email, &purpose, now).await.map_err(failed)? {
                    Issue::Sent(challenge) => {
                        if challenge.link.is_some() != policy.links {
                            return Err(format!("step {index}: a link was issued against the policy"));
                        }
                        if challenge.expires_at != now + i64::from(policy.ttl) {
                            return Err(format!("step {index}: the challenge expires at the wrong time"));
                        }
                        if expected == Outcome::Sent {
                            model.sent(*slot, challenge.code, challenge.link);
                        }
                        Outcome::Sent
                    }
                    Issue::Throttled { retry_after, .. } => {
                        if retry_after == 0 {
                            return Err(format!("step {index}: throttled with nothing to wait for"));
                        }
                        Outcome::Throttled
                    }
                };

                (expected, actual)
            }
            Step::RightCode(slot) => {
                let typed = model
                    .newest_code(*slot)
                    .map_or("AAAAAA".to_owned(), |code| code.expose().to_lowercase());
                typed_code(&mut model, *slot, typed).await?
            }
            Step::WrongCode(slot) => {
                let typed = near_miss(model.newest_code(*slot).as_ref(), &policy);
                typed_code(&mut model, *slot, typed).await?
            }
            Step::Gibberish(slot) => typed_code(&mut model, *slot, "not a code!".to_owned()).await?,
            Step::OlderCode(slot) => {
                let older = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.older_codes.last().cloned());
                let typed = older.map_or("BBBBBB".to_owned(), |code| code.expose().to_owned());
                typed_code(&mut model, *slot, typed).await?
            }
            Step::SomeoneElsesCode { at, from } => {
                let typed = model
                    .newest_code(*from)
                    .map_or("CCCCCC".to_owned(), |code| code.expose().to_owned());
                typed_code(&mut model, *at, typed).await?
            }
            Step::RightLink(slot) => {
                let link = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.newest.as_ref()?.link.clone());
                let token = link.map_or("f".repeat(64), |link| link.expose().to_owned());
                opened_link(&mut model, token).await?
            }
            Step::OlderLink(slot) => {
                let link = model
                    .inboxes
                    .get(slot)
                    .and_then(|inbox| inbox.older_links.last().cloned());
                let token = link.map_or("e".repeat(64), |link| link.expose().to_owned());
                opened_link(&mut model, token).await?
            }
            Step::UnknownLink => opened_link(&mut model, "0".repeat(64)).await?,
            Step::Wait(seconds) => {
                model.now += seconds;
                (Outcome::Waited, Outcome::Waited)
            }
            Step::Purge => (model.purge(), Outcome::Purged(engine.purge(now).await.map_err(failed)?)),
        };

        if expected != actual {
            return Err(format!(
                "step {index} ({step:?}) at +{}s: the model expects {expected:?} but the engine gave {actual:?}",
                now - START
            ));
        }
    }

    Ok(())
}
