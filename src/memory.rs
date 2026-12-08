//! A [`Store`] held in memory, for tests and for trying the engine out. It forgets everything when
//! dropped and is not shared between processes, so it is not for production.

use std::convert::Infallible;
use std::sync::{Mutex, MutexGuard};

use crate::engine::{Attempt, NewChallenge, Snapshot, Store};
use crate::identity::{Email, Purpose};
use crate::resend::{Resend, ResendPolicy, UnixSeconds};

#[derive(Debug)]
struct Row {
    id: i64,
    email: Email,
    purpose: Purpose,
    code_hash: Option<String>,
    link_hash: Option<String>,
    attempts: i64,
    created_at: UnixSeconds,
    expires_at: UnixSeconds,
}

/// Challenges kept in a list behind a lock.
#[derive(Debug, Default)]
pub struct MemoryStore {
    rows: Mutex<(i64, Vec<Row>)>,
}

impl MemoryStore {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many challenges are held, redeemable or not.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().1.len()
    }

    /// Whether no challenge is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> MutexGuard<'_, (i64, Vec<Row>)> {
        self.rows.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn newest<'a>(rows: &'a mut [Row], email: &Email, purpose: &Purpose) -> Option<&'a mut Row> {
    rows.iter_mut()
        .filter(|row| &row.email == email && &row.purpose == purpose)
        .max_by_key(|row| row.id)
}

impl Store for MemoryStore {
    type Error = Infallible;

    async fn open(&self, new: NewChallenge<'_>, resend: &ResendPolicy) -> Result<Resend, Infallible> {
        let mut guard = self.lock();
        let (last_id, rows) = &mut *guard;

        let mut sends = Vec::new();
        for row in rows
            .iter_mut()
            .filter(|row| &row.email == new.email && &row.purpose == new.purpose)
        {
            sends.push(row.created_at);
        }

        let decision = resend.decide(&sends, new.created_at);
        if decision != Resend::Allowed {
            return Ok(decision);
        }

        for row in rows
            .iter_mut()
            .filter(|row| &row.email == new.email && &row.purpose == new.purpose)
        {
            row.code_hash = None;
            row.link_hash = None;
        }

        *last_id += 1;
        rows.push(Row {
            id: *last_id,
            email: new.email.clone(),
            purpose: new.purpose.clone(),
            code_hash: Some(new.code_hash.to_owned()),
            link_hash: new.link_hash.map(str::to_owned),
            attempts: 0,
            created_at: new.created_at,
            expires_at: new.expires_at,
        });

        Ok(Resend::Allowed)
    }

    async fn count_attempt(
        &self,
        email: &Email,
        purpose: &Purpose,
        now: UnixSeconds,
        max_attempts: i64,
    ) -> Result<Option<Attempt>, Infallible> {
        let mut guard = self.lock();
        let Some(row) = newest(&mut guard.1, email, purpose) else {
            return Ok(None);
        };
        let Some(code_hash) = row.code_hash.clone() else {
            return Ok(None);
        };
        if row.expires_at <= now || row.attempts >= max_attempts {
            return Ok(None);
        }

        row.attempts += 1;

        Ok(Some(Attempt {
            id: row.id,
            code_hash,
            attempts: row.attempts,
        }))
    }

    async fn spend_code(&self, id: i64, close_link: bool) -> Result<bool, Infallible> {
        let mut guard = self.lock();
        let Some(row) = guard.1.iter_mut().find(|row| row.id == id) else {
            return Ok(false);
        };
        if row.code_hash.take().is_none() {
            return Ok(false);
        }
        if close_link {
            row.link_hash = None;
        }

        Ok(true)
    }

    async fn burn(&self, id: i64) -> Result<(), Infallible> {
        if let Some(row) = self.lock().1.iter_mut().find(|row| row.id == id) {
            row.code_hash = None;
            row.link_hash = None;
        }

        Ok(())
    }

    async fn spend_link(
        &self,
        link_hash: &str,
        now: UnixSeconds,
        close_code: bool,
    ) -> Result<Option<(Email, Purpose)>, Infallible> {
        let mut guard = self.lock();
        let Some(row) = guard
            .1
            .iter_mut()
            .find(|row| row.link_hash.as_deref() == Some(link_hash) && row.expires_at > now)
        else {
            return Ok(None);
        };

        row.link_hash = None;
        if close_code {
            row.code_hash = None;
        }

        Ok(Some((row.email.clone(), row.purpose.clone())))
    }

    async fn latest(&self, email: &Email, purpose: &Purpose) -> Result<Option<Snapshot>, Infallible> {
        Ok(newest(&mut self.lock().1, email, purpose).map(|row| Snapshot {
            code_open: row.code_hash.is_some(),
            attempts: row.attempts,
            expires_at: row.expires_at,
        }))
    }

    async fn purge(&self, before: UnixSeconds) -> Result<u64, Infallible> {
        let mut guard = self.lock();
        let held = guard.1.len();
        guard.1.retain(|row| row.created_at >= before);

        Ok((held - guard.1.len()) as u64)
    }
}
