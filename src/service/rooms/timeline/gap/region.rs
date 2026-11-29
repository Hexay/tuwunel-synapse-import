use std::{collections::HashSet, pin::pin};

use futures::StreamExt;
use ruma::{OwnedEventId, OwnedServerName, RoomId};
use tuwunel_core::{
	implement,
	utils::stream::{ReadyExt, TryIgnore},
};
use tuwunel_matrix::{event::Event, pdu::PduCount};

/// What a gap's events lack.
#[derive(Debug, Default, Eq, PartialEq)]
pub(super) struct Region {
	/// The lowest count a gap event holds.
	pub(super) lowest: Option<u64>,

	/// Each predecessor missing, with the server of the event that names it.
	pub(super) seeds: Vec<(OwnedEventId, OwnedServerName)>,
}

/// The room's events in the gap (counts above `low` up to `top`), and the
/// predecessors they lack, newest first.
#[implement(super::super::Service)]
pub(super) async fn gap_region(&self, room_id: &RoomId, low: u64, top: u64) -> Region {
	let mut events = pin!(
		self.pdus_rev(None, room_id, Some(PduCount::Normal(top.saturating_add(1))))
			.ignore_err()
			.ready_take_while(move |(count, _)| matches!(count, PduCount::Normal(c) if *c > low))
	);

	let mut region = Region::default();
	let mut asked = HashSet::new();
	while let Some((count, pdu)) = events.next().await {
		region.lowest = Some(count.into_unsigned());
		for prev in pdu.prev_events() {
			if !asked.contains(prev) && self.get_pdu_id(prev).await.is_err() {
				asked.insert(prev.to_owned());
				region
					.seeds
					.push((prev.to_owned(), pdu.sender().server_name().to_owned()));
			}
		}
	}

	region
}
