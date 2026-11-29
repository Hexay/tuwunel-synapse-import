//! When a mid-history gap is due for another fill. One that stored nothing
//! (no server answered, the policy server deferred, every event failed) waits,
//! twice as long each time; one that stored something is due again at once.
//! Kept in memory: a restart retries every gap.

use std::{collections::HashMap, sync::Mutex, time::Duration};

use tokio::time::Instant;

use crate::rooms::short::ShortRoomId;

const RETRY_FIRST: Duration = Duration::from_mins(1);

const RETRY_MAX: Duration = Duration::from_hours(24);

/// (shortroomid, count of the event that followed the gap), which stays put
/// as the gap fills.
pub(super) type Top = (ShortRoomId, u64);

#[derive(Default)]
pub(in super::super) struct Retries(Mutex<HashMap<Top, (Instant, Duration)>>);

impl Retries {
	pub(super) fn due(&self, top: Top) -> bool {
		self.0
			.lock()
			.expect("locked")
			.get(&top)
			.is_none_or(|(at, _)| Instant::now() >= *at)
	}

	pub(super) fn record(&self, top: Top, stalled: bool) {
		let mut retries = self.0.lock().expect("locked");
		if !stalled {
			retries.remove(&top);
			return;
		}

		let delay = next_delay(retries.get(&top).map(|&(_, delay)| delay));
		retries.insert(top, (from_now(delay), delay));
	}
}

pub(super) fn from_now(delay: Duration) -> Instant {
	let now = Instant::now();
	now.checked_add(delay).unwrap_or(now)
}

pub(super) fn next_delay(previous: Option<Duration>) -> Duration {
	previous
		.map_or(RETRY_FIRST, |delay| delay.saturating_mul(2))
		.min(RETRY_MAX)
}
