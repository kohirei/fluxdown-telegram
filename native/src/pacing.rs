// SPDX-License-Identifier: GPL-3.0-only
use crate::errors::RateLimit;
use anyhow::Result;
use serde_json::json;
use std::{sync::Mutex, time::Duration};
use tokio::time::{Instant, sleep_until};

const MAX_WAIT_SECONDS: u64 = 120;
const MAX_TOTAL_SECONDS: u64 = 300;

// Shared by requests on one download connection, not by unrelated connections.
#[derive(Default)]
pub struct Cooldown(Mutex<Option<Instant>>);

impl Cooldown {
    pub fn until(&self, now: Instant) -> Option<Instant> {
        self.0.lock().unwrap().filter(|&until| until > now)
    }

    pub fn defer(&self, until: Instant) {
        let mut deadline = self.0.lock().unwrap();
        *deadline = Some(deadline.map_or(until, |old| old.max(until)));
    }
}

// Each chunk (or media lookup) has its own budget. A long file can make
// progress for hours without unrelated, occasional waits exhausting it.
#[derive(Default)]
pub struct WaitBudget {
    seconds: u64,
}

impl WaitBudget {
    pub async fn wait(&mut self, id: &str, until: Instant, jitter: Duration) -> Result<()> {
        let delay = until.saturating_duration_since(Instant::now());
        let seconds = delay.as_secs() + u64::from(delay.subsec_nanos() != 0);
        // Count an already elapsed wait too: a concurrent attempt may have
        // consumed the entire delay before returning its own error.
        self.seconds += seconds.max(1);
        if seconds > MAX_WAIT_SECONDS || self.seconds > MAX_TOTAL_SECONDS {
            return Err(RateLimit(seconds.max(1)).into());
        }
        if seconds > 2 {
            println!("{}", json!({"id":id,"type":"throttled","seconds":seconds}));
        }
        sleep_until(until + jitter).await;
        Ok(())
    }
}
