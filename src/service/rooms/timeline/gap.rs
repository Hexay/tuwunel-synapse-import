//! Mid-history gaps an import carried over from Synapse: an event whose
//! predecessors Synapse never fetched (its `event_backward_extremities`).
//! Backfill only prepends below a room's oldest event, so the importer reserves
//! counts just below each such event (`reserve_history_gap`), and a backward
//! `/messages` page that reaches the gap fetches the missing events from the
//! room's servers into those counts (`fill_history_gaps`), where they page in
//! depth order between the events around the gap, as on Synapse.
//!
//! A gap's events are the room's between its free counts and the event that
//! first followed it. Each fill asks for every predecessor any of them lacks,
//! and writes only below the lowest of them, so a stale row never overwrites
//! one. A gap closes when none lacks a predecessor or its counts run out; a
//! fill that stores nothing waits before the next (`Retries`).

mod imported;
mod region;
mod retries;
#[cfg(test)]
mod tests;

use std::{num::NonZeroUsize, pin::pin, time::Duration};

use futures::{FutureExt, Stream, StreamExt};
use ruma::{RoomId, ServerName};
use serde_json::value::RawValue as RawJsonValue;
use tokio::time::{Instant, timeout_at};
use tuwunel_core::{
	Result, debug, implement,
	utils::stream::{ReadyExt, TryIgnore},
	warn,
};
use tuwunel_matrix::pdu::PduCount;

pub use self::imported::ImportGap;
pub(super) use self::retries::Retries;
use super::{
	Backfilled,
	backfill::{BACKFILL_ATTEMPT_LIMIT, BACKFILL_LIMIT, ingestion_order},
};
use crate::{
	fetcher::{Op, Opts},
	rooms::short::ShortRoomId,
};

/// Counts the importer skips per gap. Only the upper half is used: another
/// room's appends may take the counts just past the first of the two
/// increments, never 2^15 of them between two consecutive increments.
const GAP_COUNTS: u64 = 1 << 16;

/// Events one gap holds: the upper half of its counts.
const GAP_EVENTS: u64 = GAP_COUNTS / 2;

/// Gaps one backward page fills, nearest first.
const GAPS_PER_PAGE: usize = 2;

/// What one backward page spends on gaps, waiting on another page's included.
const FILL_BUDGET: Duration = Duration::from_secs(20);

/// The free counts below a gap's oldest event, both bounds exclusive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GapReservation {
	low: u64,
	high: u64,
}

/// (shortroomid, count of the gap's lowest stored event)
type Key = (ShortRoomId, u64);

/// (free counts' exclusive bounds, count of the event that followed the gap)
type Row = (u64, u64, u64);

type Gap = (Key, Row);

enum Fill {
	Closed,
	Progress,
	Stalled,
}

/// Skips the counter past a block of counts no event will take, for the
/// importer to call right before appending an event that follows a gap.
#[implement(super::Service)]
#[must_use]
pub fn reserve_history_gap(&self) -> GapReservation {
	let below = *self.services.globals.next_count();
	let above = *self
		.services
		.globals
		.next_count_at_least(below.saturating_add(GAP_COUNTS));

	GapReservation::between(below, above)
}

impl GapReservation {
	fn between(below: u64, above: u64) -> Self {
		// Further than asked: others took the whole block meanwhile.
		let low = if above == below.saturating_add(GAP_COUNTS) {
			above.saturating_sub(GAP_EVENTS.saturating_add(1))
		} else {
			above
		};

		Self { low, high: above }
	}

	#[cfg(test)]
	fn events(self) -> u64 {
		self.high
			.saturating_sub(self.low)
			.saturating_sub(1)
	}
}

/// Records that the event at `pdu_id`, appended after `reserve_history_gap`
/// gave `reservation`, follows events this server lacks.
#[implement(super::Service)]
pub fn mark_history_gap(&self, pdu_id: &super::RawPduId, reservation: GapReservation) {
	let shortroomid = u64::from_be_bytes(pdu_id.shortroomid());
	let count = pdu_id.pdu_count().into_unsigned();
	let row: Row = (reservation.low, reservation.high, count);
	self.db
		.roomcount_historygap
		.put((shortroomid, count), row);
}

/// Fills the gaps a backward page of `limit` events from `from` reaches, at
/// most `GAPS_PER_PAGE` of those due, within `FILL_BUDGET`.
#[implement(super::Service)]
#[tracing::instrument(skip(self), level = "debug")]
pub async fn fill_history_gaps(&self, room_id: &RoomId, from: PduCount, limit: usize) {
	let PduCount::Normal(from) = from else {
		return;
	};

	let Ok(shortroomid) = self.services.short.get_shortroomid(room_id).await else {
		return;
	};

	// The common case, a room with no gap below the page, costs one seek.
	if pin!(self.gaps_below(shortroomid, from))
		.next()
		.await
		.is_none()
	{
		return;
	}

	let (seen, lowest) = self
		.pdus_rev(None, room_id, Some(PduCount::Normal(from)))
		.ignore_err()
		.take(limit)
		.ready_fold((0_usize, PduCount::Normal(from)), |(seen, _), (count, _)| {
			(seen.saturating_add(1), count)
		})
		.await;

	let deadline = retries::from_now(FILL_BUDGET);
	let Ok(_lock) = timeout_at(deadline, self.mutex_gap.lock(room_id)).await else {
		debug!(%room_id, "Another page spent this one's budget filling the room's gaps");
		return;
	};

	// Read under the lock, so what a page this one waited on did is seen.
	let reached = move |((_, count), _): &Gap| seen < limit || PduCount::Normal(*count) >= lowest;
	let gaps: Vec<Gap> = self
		.gaps_below(shortroomid, from)
		.ready_take_while(reached)
		.ready_filter(|&((room, _), (_, _, top))| self.gap_retries.due((room, top)))
		.take(GAPS_PER_PAGE)
		.collect()
		.await;

	for gap in gaps {
		let fill = self
			.fill_history_gap(room_id, gap, deadline)
			.boxed()
			.await
			.unwrap_or_else(|e| {
				warn!(%room_id, "Mid-history gap not filled: {e}");
				Fill::Stalled
			});

		let ((room, _), (_, _, top)) = gap;
		self.gap_retries
			.record((room, top), matches!(fill, Fill::Stalled));
	}
}

#[implement(super::Service)]
fn gaps_below(&self, shortroomid: ShortRoomId, from: u64) -> impl Stream<Item = Gap> + Send + '_ {
	let below: Key = (shortroomid, from.saturating_sub(1));
	self.db
		.roomcount_historygap
		.rev_stream_from::<Key, Row, _>(&below)
		.ignore_err()
		.ready_take_while(move |((room, _), _): &Gap| *room == shortroomid)
}

#[implement(super::Service)]
async fn fill_history_gap(&self, room_id: &RoomId, gap: Gap, deadline: Instant) -> Result<Fill> {
	let (key, (low, high, top)) = gap;
	let region = self.gap_region(room_id, low, top).await;
	let mut next = free_top(region.lowest, high);
	if region.seeds.is_empty() || next <= low.saturating_add(1) {
		self.db.roomcount_historygap.del(key);
		return Ok(Fill::Closed);
	}

	let free_top = next;
	for (seed, hint) in region.seeds {
		if next <= low.saturating_add(1) || Instant::now() >= deadline {
			break;
		}

		// Brought in by an earlier seed's batch.
		if self.get_pdu_id(&seed).await.is_ok() {
			continue;
		}

		let room =
			usize::try_from(next.saturating_sub(low).saturating_sub(1)).unwrap_or(usize::MAX);
		let opts = Opts::new(Op::Backfill, room_id.to_owned())
			.event_id(seed.clone())
			.hint(hint)
			.attempt_limit(BACKFILL_ATTEMPT_LIMIT)
			.backfill_limit(
				NonZeroUsize::new(room).map_or(BACKFILL_LIMIT, |room| room.min(BACKFILL_LIMIT)),
			);

		let Ok(Ok(outcome)) = timeout_at(deadline, self.services.fetcher.fetch(opts)).await
		else {
			debug!(%room_id, %seed, "No server answered for a mid-history gap");
			continue;
		};

		let pdus: Vec<Box<RawJsonValue>> = serde_json::from_slice(&outcome.bytes)?;
		if self
			.ingest_gap_batch(room_id, &outcome.origin, pdus, low, &mut next)
			.await
		{
			break;
		}
	}

	let (shortroomid, count) = key;
	let lowest = if next < free_top {
		next
	} else {
		region.lowest.unwrap_or(count)
	};
	if key != (shortroomid, lowest) {
		self.db.roomcount_historygap.del(key);
	}

	let row: Row = (low, next, top);
	self.db
		.roomcount_historygap
		.put((shortroomid, lowest), row);

	debug!(%room_id, filled = free_top.saturating_sub(next), "Filled a mid-history gap");
	Ok(if next < free_top { Fill::Progress } else { Fill::Stalled })
}

/// The exclusive top of a gap's free counts: below its lowest stored event,
/// which a row read before another fill moved it can be under.
fn free_top(lowest: Option<u64>, high: u64) -> u64 {
	lowest.map_or(high, |lowest| lowest.min(high))
}

/// Stores a fetched batch newest first at the counts below `next`, moving it
/// down. Returns whether the room's policy server deferred an event, which ends
/// the fill as it ends a backfill, nothing older going in past it.
#[implement(super::Service)]
async fn ingest_gap_batch(
	&self,
	room_id: &RoomId,
	origin: &ServerName,
	pdus: Vec<Box<RawJsonValue>>,
	low: u64,
	next: &mut u64,
) -> bool {
	for pdu in ingestion_order(pdus) {
		if *next <= low.saturating_add(1) {
			break;
		}

		let at = next.saturating_sub(1);
		match self
			.backfill_pdu_at(room_id, origin, pdu, Some(at))
			.await
		{
			| Ok(Backfilled::Prepended) => *next = at,
			| Ok(Backfilled::Deferred) => return true,
			| Ok(Backfilled::Skipped) => {},
			| Err(e) => debug!(%room_id, "Mid-history gap event not stored: {e}"),
		}
	}

	false
}
