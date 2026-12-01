//! A delta import's share of the gaps: history Synapse backfilled into one
//! since the shadow import goes into the gap's free counts, newest first, as
//! `fill_history_gap` stores what the room's servers answer.

use std::pin::pin;

use futures::StreamExt;
use ruma::{CanonicalJsonObject, RoomId};
use tuwunel_core::{
	Err, Result, implement,
	utils::stream::{ReadyExt, TryIgnore},
};
use tuwunel_matrix::pdu::{PduCount, PduEvent, PduId, RawPduId};

use super::{Gap, Key, Row, free_top};

/// An open gap, with the depths of the events around it.
#[derive(Clone, Copy, Debug)]
pub struct ImportGap {
	key: Key,
	low: u64,
	start: u64,
	next: u64,
	top: u64,

	/// The depth of the gap's lowest stored event. An event at that depth
	/// fits below it: backfill numbers below every live event, and an earlier
	/// run of the same fill stored the newer of two forks first.
	above: u64,

	/// The depth of the room's nearest event below the gap's counts.
	below: Option<u64>,
}

impl ImportGap {
	/// Whether an event at `depth` lies between the events around the gap.
	#[must_use]
	pub fn fits(&self, depth: u64) -> bool {
		depth <= self.above && self.below.is_none_or(|below| depth >= below)
	}

	/// The events the gap's counts still hold.
	#[must_use]
	pub fn free(&self) -> u64 {
		self.next
			.saturating_sub(self.low)
			.saturating_sub(1)
	}
}

/// The room's open gaps, the newest first.
#[implement(super::super::Service)]
pub async fn import_gaps(&self, room_id: &RoomId) -> Vec<ImportGap> {
	let Ok(shortroomid) = self.services.short.get_shortroomid(room_id).await else {
		return Vec::new();
	};

	let rows: Vec<Gap> = self
		.gaps_below(shortroomid, u64::MAX)
		.collect()
		.await;
	let mut gaps = Vec::with_capacity(rows.len());
	for (key, (low, high, top)) in rows {
		let Some((lowest, above)) = self.lowest_between(room_id, low, top).await else {
			continue;
		};

		let below =
			pin!(self.pdus_rev(None, room_id, Some(PduCount::Normal(low.saturating_add(1)))))
				.ignore_err()
				.next()
				.await
				.map(|(_, pdu)| u64::from(pdu.depth));

		let next = free_top(Some(lowest), high);
		gaps.push(ImportGap {
			key,
			low,
			start: next,
			next,
			top,
			above,
			below,
		});
	}

	gaps
}

/// The count and depth of the room's lowest event above `low` up to `top`.
#[implement(super::super::Service)]
async fn lowest_between(&self, room_id: &RoomId, low: u64, top: u64) -> Option<(u64, u64)> {
	self.pdus_rev(None, room_id, Some(PduCount::Normal(top.saturating_add(1))))
		.ignore_err()
		.ready_take_while(move |(count, _)| matches!(count, PduCount::Normal(c) if *c > low))
		.ready_fold(None, |_, (count, pdu)| Some((count.into_unsigned(), u64::from(pdu.depth))))
		.await
}

/// Stores an imported event at the gap's next free count. Callers go newest
/// first, then `save_import_gap`.
#[implement(super::super::Service)]
pub async fn insert_imported_in_gap(
	&self,
	gap: &mut ImportGap,
	pdu: &PduEvent,
	json: &CanonicalJsonObject,
) -> Result<RawPduId> {
	if gap.free() == 0 {
		return Err!("The history gap's counts are taken");
	}

	let at = gap.next.saturating_sub(1);
	let pdu_id: RawPduId = PduId {
		shortroomid: gap.key.0,
		count: PduCount::Normal(at),
	}
	.into();

	let insert_lock = self.mutex_insert.lock(&pdu.room_id).await;
	self.prepend_backfill_pdu(
		&pdu_id,
		&pdu.room_id,
		&pdu.event_id,
		u64::from(pdu.origin_server_ts),
		json,
	);
	drop(insert_lock);

	self.index_backfilled_pdu(gap.key.0, &pdu_id, pdu);
	gap.next = at;
	Ok(pdu_id)
}

/// Indexes an imported event's searchable content again, for one stored by a
/// run that stopped before it indexed it.
#[implement(super::super::Service)]
pub fn index_imported_pdu(&self, pdu_id: &RawPduId, pdu: &PduEvent) {
	self.index_backfilled_pdu(u64::from_be_bytes(pdu_id.shortroomid()), pdu_id, pdu);
}

/// Moves the gap's row to its new lowest event, as a fill from peers does;
/// the next `/messages` fill closes it once nothing is missing.
#[implement(super::super::Service)]
pub fn save_import_gap(&self, gap: &ImportGap) {
	if gap.next >= gap.start {
		return;
	}

	let (shortroomid, _) = gap.key;
	self.db.roomcount_historygap.del(gap.key);
	let row: Row = (gap.low, gap.next, gap.top);
	self.db
		.roomcount_historygap
		.put((shortroomid, gap.next), row);
}

#[cfg(test)]
mod tests {
	use super::ImportGap;

	fn gap(below: Option<u64>) -> ImportGap {
		ImportGap {
			key: (1, 100),
			low: 10,
			start: 100,
			next: 100,
			top: 100,
			above: 50,
			below,
		}
	}

	#[test]
	fn an_event_fits_between_the_depths_around_the_gap() {
		let between = gap(Some(20));
		assert!(between.fits(20), "a fork at the depth below");
		assert!(between.fits(49));
		assert!(between.fits(50), "a fork at the depth of the event after the gap");
		assert!(!between.fits(51), "not above the event after the gap");
		assert!(!between.fits(19), "older than the event below the gap");
		assert!(gap(None).fits(0), "nothing below the gap");
		assert_eq!(between.free(), 89, "the counts between 10 and 100, both exclusive");
	}
}
