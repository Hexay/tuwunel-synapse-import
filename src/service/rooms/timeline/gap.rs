//! Mid-history gaps an import carried over from Synapse: an event whose
//! predecessors Synapse never fetched (its `event_backward_extremities`).
//! Backfill only prepends below a room's oldest event, so the importer reserves
//! counts just below each such event (`reserve_history_gap`), and a backward
//! `/messages` page that reaches it fetches the missing events from the room's
//! servers into those counts (`fill_history_gaps`), where they page in depth
//! order between the events around the gap, as on Synapse.

use std::pin::pin;

use futures::{FutureExt, StreamExt};
use ruma::{OwnedEventId, RoomId};
use serde_json::value::RawValue as RawJsonValue;
use tuwunel_core::{
	Result, debug, implement,
	utils::stream::{IterStream, ReadyExt, TryIgnore},
	warn,
};
use tuwunel_matrix::{
	event::Event,
	pdu::{PduCount, PduEvent, PduId, RawPduId},
};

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

/// The free counts below a gap's oldest event, both bounds exclusive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GapReservation {
	low: u64,
	high: u64,
}

/// (shortroomid, count of the event whose predecessors are missing)
type Key = (ShortRoomId, u64);

type Gap = (Key, (u64, u64));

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

	// Further than asked: others took the whole block meanwhile.
	let low = if above == below.saturating_add(GAP_COUNTS) {
		above.saturating_sub(GAP_COUNTS / 2)
	} else {
		above
	};

	GapReservation { low, high: above }
}

/// Records that the event at `pdu_id`, appended after `reserve_history_gap`
/// gave `reservation`, follows events this server lacks.
#[implement(super::Service)]
pub fn mark_history_gap(&self, pdu_id: &RawPduId, reservation: GapReservation) {
	let shortroomid = u64::from_be_bytes(pdu_id.shortroomid());
	let count = pdu_id.pdu_count().into_unsigned();
	self.db
		.roomcount_historygap
		.put((shortroomid, count), (reservation.low, reservation.high));
}

/// Fills the gaps a backward page of `limit` events from `from` reaches.
///
/// Each gets one `/backfill` request for its oldest event's missing
/// predecessors, asked first of that event's origin. A gap the answer leaves
/// open moves to its new oldest event; one closed, out of counts, or answered
/// with nothing new is dropped; one no server answered waits for the next page.
#[implement(super::Service)]
#[tracing::instrument(skip(self), level = "debug")]
pub async fn fill_history_gaps(&self, room_id: &RoomId, from: PduCount, limit: usize) {
	let PduCount::Normal(from) = from else {
		return;
	};

	let Ok(shortroomid) = self.services.short.get_shortroomid(room_id).await else {
		return;
	};

	let in_room = move |((room, _), _): &Gap| *room == shortroomid;
	let below_from = (shortroomid, from.saturating_sub(1));
	let nearest = pin!(
		self.db
			.roomcount_historygap
			.rev_stream_from::<Key, (u64, u64), _>(&below_from)
			.ignore_err()
			.ready_take_while(in_room)
	)
	.next()
	.await;

	// The common case, a room with no gap below the page, costs one seek.
	if nearest.is_none() {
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

	let reached = move |((_, count), _): &Gap| seen < limit || PduCount::Normal(*count) >= lowest;
	let gaps: Vec<Gap> = self
		.db
		.roomcount_historygap
		.rev_stream_from::<Key, (u64, u64), _>(&below_from)
		.ignore_err()
		.ready_take_while(in_room)
		.ready_take_while(reached)
		.collect()
		.await;

	let _lock = self.mutex_gap.lock(room_id).await;
	for gap in gaps {
		self.fill_history_gap(room_id, gap)
			.boxed()
			.await
			.unwrap_or_else(|e| warn!(%room_id, "Mid-history gap not filled: {e}"));
	}
}

#[implement(super::Service)]
async fn fill_history_gap(&self, room_id: &RoomId, gap: Gap) -> Result {
	let ((shortroomid, count), (low, high)) = gap;
	let pdu_id: RawPduId = PduId {
		shortroomid,
		count: PduCount::Normal(count),
	}
	.into();

	// Filled already by a page this one waited on.
	let Ok(oldest) = self.get_pdu_from_id(&pdu_id).await else {
		self.db
			.roomcount_historygap
			.del((shortroomid, count));
		return Ok(());
	};

	let missing = self.missing_prev_events(&oldest).await;
	let room = usize::try_from(high.saturating_sub(low).saturating_sub(1)).unwrap_or(usize::MAX);
	let Some(seed) = missing.first().filter(|_| room > 0) else {
		self.db
			.roomcount_historygap
			.del((shortroomid, count));
		return Ok(());
	};

	let limit = BACKFILL_LIMIT.min(room.try_into().unwrap_or(BACKFILL_LIMIT));
	let opts = Opts::new(Op::Backfill, room_id.to_owned())
		.event_id(seed.clone())
		.hint(oldest.sender().server_name().to_owned())
		.attempt_limit(BACKFILL_ATTEMPT_LIMIT)
		.backfill_limit(limit);

	let Ok(outcome) = self.services.fetcher.fetch(opts).await else {
		debug!(%room_id, %seed, "No server answered for a mid-history gap");
		return Ok(());
	};

	let pdus: Vec<Box<RawJsonValue>> = serde_json::from_slice(&outcome.bytes)?;
	let mut next = high;
	for pdu in ingestion_order(pdus) {
		if next <= low.saturating_add(1) {
			break;
		}

		let at = next.saturating_sub(1);
		match self
			.backfill_pdu_at(room_id, &outcome.origin, pdu, Some(at))
			.await
		{
			| Ok(Backfilled::Prepended) => next = at,
			| Ok(Backfilled::Deferred) => break,
			| Ok(Backfilled::Skipped) | Err(_) => {},
		}
	}

	self.db
		.roomcount_historygap
		.del((shortroomid, count));
	let filled = usize::try_from(high.saturating_sub(next)).unwrap_or(usize::MAX);
	let new_oldest: RawPduId = PduId {
		shortroomid,
		count: PduCount::Normal(next),
	}
	.into();
	let still_open = match self.get_pdu_from_id(&new_oldest).await {
		| Ok(pdu) if filled > 0 => !self.missing_prev_events(&pdu).await.is_empty(),
		| _ => false,
	};

	if still_open {
		self.db
			.roomcount_historygap
			.put((shortroomid, next), (low, next));
	}

	debug!(%room_id, filled, still_open, origin = %outcome.origin, "Filled a mid-history gap");
	Ok(())
}

#[implement(super::Service)]
async fn missing_prev_events(&self, pdu: &PduEvent) -> Vec<OwnedEventId> {
	pdu.prev_events()
		.stream()
		.filter_map(async |prev| {
			self.get_pdu_id(prev)
				.await
				.is_err()
				.then(|| prev.to_owned())
		})
		.collect()
		.await
}
