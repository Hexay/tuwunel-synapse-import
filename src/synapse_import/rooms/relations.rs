//! Relations imported before, or without, the event they relate to.
//!
//! An imported thread reply whose root can't hold its thread is appended as a
//! plain message: Synapse keeps replies whose root it purged, rejected,
//! soft-failed, holds only as an outlier, or that is in another room, a state
//! event or a relation's child. Depth order can also put any relation's target
//! after it, and the append then has no target to record it against. Once a
//! room's events are all in, the relations whose target has since been
//! appended, by this run or a later one, are recorded; every reply still
//! without its thread is reported, whichever run appended it.

use std::collections::BTreeMap;

use ruma::{EventId, OwnedEventId, RoomId, events::relation::RelationType};
use tuwunel_core::{Result, utils::result::NotFound};
use tuwunel_matrix::PduCount;
use tuwunel_service::{Services, rooms::timeline::Degraded};

use super::{
	super::{Report, shadow::Since, source::Source},
	events::room_params,
};

/// A relation Synapse recorded in the room.
pub(super) struct Related {
	pub(super) child: OwnedEventId,
	pub(super) parent: OwnedEventId,
	pub(super) rel_type: RelationType,

	/// The child is one of the events this import appends: any, or a delta's.
	pub(super) in_window: bool,
}

/// This run's replies appended without their thread, each with its root.
#[derive(Default)]
pub(super) struct Orphans(Vec<(OwnedEventId, OwnedEventId)>);

impl Orphans {
	/// Reports the effects `event_id`'s append left out, and keeps it when it
	/// is a reply whose root couldn't hold its thread; returns whether it did.
	pub(super) fn note(
		&mut self,
		room_id: &RoomId,
		event_id: &EventId,
		degraded: Degraded,
		report: &mut Report,
	) -> bool {
		for e in degraded.effects {
			report.skip(format!(
				"{room_id} event {event_id}: imported without one of its effects: {e}"
			));
		}

		let orphaned = degraded.orphaned_from.is_some();
		if let Some(root) = degraded.orphaned_from {
			self.0.push((event_id.to_owned(), root));
		}

		orphaned
	}

	pub(super) fn len(&self) -> usize { self.0.len() }
}

/// Records every relation of the room whose target was appended after it,
/// then reports each appended thread reply whose root still can't hold its
/// thread: this run's, and those of a run that stopped before reporting them.
pub(super) async fn relate_late(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	since: Option<Since>,
	orphans: Orphans,
	report: &mut Report,
) -> Result {
	let synapse = relations(source, room_id, since).await?;
	let thread = RelationType::Thread;
	services
		.timeline
		.relate_late_children(
			synapse
				.iter()
				.map(|related| (&*related.child, &*related.parent, &related.rel_type))
				.chain(
					orphans
						.0
						.iter()
						.map(|(reply, root)| (&**reply, &**root, &thread)),
				),
		)
		.await?;

	let replies: BTreeMap<_, _> = synapse
		.into_iter()
		.filter(|related| related.in_window && related.rel_type == thread)
		.map(|related| (related.child, related.parent))
		.chain(orphans.0)
		.collect();

	for (reply, root) in replies {
		if !appended(services, &reply).await? {
			continue;
		}

		if let Some(gap) = services
			.timeline
			.thread_root_gap(&root, room_id)
			.await?
		{
			report.skip(format!(
				"{room_id} event {reply}: its thread root {root} {gap}, so it was imported as a \
				 plain message"
			));
			Report::count(&mut report.orphan_thread_replies);
		}
	}

	Ok(())
}

/// Whether `event_id` is in the timeline as an appended event: prepended
/// history records no thread at all.
async fn appended(services: &Services, event_id: &EventId) -> Result<bool> {
	Ok(services
		.timeline
		.get_pdu_id(event_id)
		.await
		.optional()?
		.is_some_and(|pdu_id| matches!(pdu_id.pdu_count(), PduCount::Normal(_))))
}

/// The room's relations Synapse recorded; rows with an invalid event ID are
/// passed over.
pub(super) async fn relations(
	source: &Source,
	room_id: &RoomId,
	since: Option<Since>,
) -> Result<Vec<Related>> {
	let sql = format!(
		"SELECT r.event_id, r.relates_to_id, r.relation_type, TRUE {} FROM event_relations r \
		 JOIN events e USING (event_id) WHERE e.room_id = $1",
		Since::condition_of(since, 1)
	);
	let positions = since.map(|since| since.params());
	let positions = positions
		.as_ref()
		.map_or(&[][..], |positions| positions.as_slice());

	let rows = source
		.rows(&sql, &room_params(&room_id.as_str(), positions))
		.await?;

	Ok(rows
		.iter()
		.filter_map(|row| {
			Some(Related {
				child: OwnedEventId::try_from(row.get::<_, &str>(0)).ok()?,
				parent: OwnedEventId::try_from(row.get::<_, &str>(1)).ok()?,
				rel_type: row.get::<_, &str>(2).into(),
				in_window: row.get(3),
			})
		})
		.collect())
}
