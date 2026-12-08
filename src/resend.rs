//! How often one address may be sent a new challenge: a cooldown that grows with each send, and a
//! cap on sends in a rolling window.

/// Seconds since the Unix epoch.
pub type UnixSeconds = i64;

/// The limits on sending challenges to one address for one purpose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResendPolicy {
    /// Seconds to wait after the first send in a window.
    pub cooldown_base: u32,
    /// What the wait is multiplied by for each further send in the window.
    pub cooldown_factor: u32,
    /// The longest wait between two sends, in seconds.
    pub cooldown_max: u32,
    /// Length of the rolling window, in seconds.
    pub window: u32,
    /// Sends allowed in one window.
    pub max_sends: u32,
}

impl Default for ResendPolicy {
    fn default() -> Self {
        Self {
            cooldown_base: 30,
            cooldown_factor: 2,
            cooldown_max: 15 * 60,
            window: 60 * 60,
            max_sends: 5,
        }
    }
}

/// Why a send was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Throttle {
    /// The last send was too recent.
    Cooldown,
    /// The window already holds as many sends as it allows.
    WindowCap,
}

/// Whether a challenge may be sent now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resend {
    /// Send it.
    Allowed,
    /// Don't, and try again no sooner than `retry_after` seconds from now.
    Denied {
        /// Which limit refused the send.
        reason: Throttle,
        /// Seconds after which a send is allowed if none happens in between, always at least 1.
        retry_after: u32,
    },
}

impl ResendPolicy {
    /// How far back a send still counts against either limit, in seconds.
    #[must_use]
    pub fn memory(&self) -> u32 {
        self.window.max(self.cooldown_max)
    }

    /// The wait after the `count`th send in a window.
    fn cooldown_after(&self, count: usize) -> i64 {
        let steps = u32::try_from(count.saturating_sub(1)).unwrap_or(u32::MAX);
        let wait = u64::from(self.cooldown_factor)
            .checked_pow(steps)
            .and_then(|growth| growth.checked_mul(u64::from(self.cooldown_base)))
            .unwrap_or(u64::MAX);

        i64::try_from(wait.min(u64::from(self.cooldown_max))).unwrap_or(i64::MAX)
    }

    /// Decides whether a challenge may be sent at `now`, given when earlier ones were sent.
    ///
    /// `sends` may be in any order and may include sends older than the window.
    #[must_use]
    pub fn decide(&self, sends: &[UnixSeconds], now: UnixSeconds) -> Resend {
        let window = i64::from(self.window);
        let mut recent: Vec<UnixSeconds> = sends.iter().copied().filter(|&at| at > now - window).collect();
        recent.sort_unstable();
        let Some(&last) = recent.last() else {
            return Resend::Allowed;
        };

        let mut blocked_until = now;
        let mut reason = Throttle::Cooldown;

        let cooldown_until = last + self.cooldown_after(recent.len());
        if cooldown_until > blocked_until {
            blocked_until = cooldown_until;
        }
        // The window has room again once enough of its oldest sends have left it.
        let max_sends = (self.max_sends as usize).max(1);
        if recent.len() >= max_sends {
            let frees_at = recent[recent.len() - max_sends] + window;
            if frees_at > blocked_until {
                blocked_until = frees_at;
                reason = Throttle::WindowCap;
            }
        }

        if blocked_until > now {
            return Resend::Denied {
                reason,
                retry_after: u32::try_from(blocked_until - now).unwrap_or(u32::MAX),
            };
        }

        Resend::Allowed
    }
}
