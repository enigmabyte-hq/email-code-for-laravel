//! Properties of the resend limits.

use email_code_for_laravel::{Resend, ResendPolicy, Throttle};
use proptest::prelude::*;

fn policy() -> impl Strategy<Value = ResendPolicy> {
    (0_u32..=60, 1_u32..=4, 0_u32..=600, 1_u32..=3600, 1_u32..=8).prop_map(
        |(cooldown_base, cooldown_factor, cooldown_max, window, max_sends)| ResendPolicy {
            cooldown_base,
            cooldown_factor,
            cooldown_max,
            window,
            max_sends,
        },
    )
}

proptest! {
    /// However often someone asks, no window ever holds more sends than allowed, and two sends
    /// are never closer than the first cooldown.
    #[test]
    fn no_schedule_of_requests_beats_the_limits(policy in policy(), gaps in prop::collection::vec(0_i64..=900, 1..200)) {
        let mut now = 1_700_000_000_i64;
        let mut sends: Vec<i64> = Vec::new();

        for gap in gaps {
            now += gap;
            if policy.decide(&sends, now) == Resend::Allowed {
                sends.push(now);
            }
        }

        let window = i64::from(policy.window);
        for (index, &at) in sends.iter().enumerate() {
            let in_window = sends.iter().filter(|&&other| other >= at && other < at + window).count();
            prop_assert!(in_window <= policy.max_sends as usize);

            if let Some(&next) = sends.get(index + 1)
                && next - at < window
            {
                prop_assert!(next - at >= i64::from(policy.cooldown_base.min(policy.cooldown_max)));
            }
        }
    }

    /// A refusal says how long to wait, and waiting that long is always enough. When the cooldown
    /// is what refused, one second sooner is still refused.
    #[test]
    fn waiting_out_retry_after_is_enough(policy in policy(), offsets in prop::collection::vec(0_i64..=4000, 1..10), wait in 0_i64..=4000) {
        let start = 1_700_000_000_i64;
        let sends: Vec<i64> = offsets.iter().map(|offset| start + offset).collect();
        let now = start + 4000 + wait - 2000;

        if let Resend::Denied { reason, retry_after } = policy.decide(&sends, now) {
            let retry_after = i64::from(retry_after);
            prop_assert!(retry_after >= 1);
            prop_assert_eq!(policy.decide(&sends, now + retry_after), Resend::Allowed);

            let window = i64::from(policy.window);
            let recent = |at: i64| sends.iter().filter(|&&sent| sent > at - window).count();
            if reason == Throttle::WindowCap {
                prop_assert!(recent(now) >= policy.max_sends as usize);
                prop_assert_ne!(policy.decide(&sends, now + retry_after - 1), Resend::Allowed);
            } else if recent(now + retry_after - 1) == recent(now) {
                prop_assert_ne!(policy.decide(&sends, now + retry_after - 1), Resend::Allowed);
            }
        }
    }

    #[test]
    fn the_order_of_earlier_sends_does_not_matter(policy in policy(), mut sends in prop::collection::vec(0_i64..=5000, 0..12), now in 0_i64..=9000) {
        let decision = policy.decide(&sends, now);
        sends.reverse();

        prop_assert_eq!(policy.decide(&sends, now), decision);
    }
}

#[test]
fn the_default_cooldown_doubles_and_the_window_caps_sends() {
    let policy = ResendPolicy::default();
    let denied = |reason, retry_after| Resend::Denied { reason, retry_after };

    assert_eq!(policy.decide(&[], 0), Resend::Allowed);
    assert_eq!(policy.decide(&[0], 29), denied(Throttle::Cooldown, 1));
    assert_eq!(policy.decide(&[0], 30), Resend::Allowed);
    assert_eq!(policy.decide(&[0, 30], 89), denied(Throttle::Cooldown, 1));
    assert_eq!(policy.decide(&[0, 30], 90), Resend::Allowed);
    assert_eq!(policy.decide(&[0, 30, 90], 210), Resend::Allowed);
    assert_eq!(policy.decide(&[0, 30, 90, 210], 450), Resend::Allowed);
    // Five sends in the hour: the next waits for the first to leave the window.
    assert_eq!(
        policy.decide(&[0, 30, 90, 210, 450], 3000),
        denied(Throttle::WindowCap, 600)
    );
    assert_eq!(policy.decide(&[0, 30, 90, 210, 450], 3600), Resend::Allowed);
}
