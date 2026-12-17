//! Relations imported before, or without, the event they relate to.
//!
//! An imported thread reply whose root isn't in the timeline is appended as a
//! plain message: Synapse keeps replies whose root it purged, rejected,
//! soft-failed, holds only as an outlier or in another room. Depth order can
//! also put any relation's target after it, and the append then has no target
//! to record it against. Once a room's events are all in, the relations whose
//! target has since been appended, by this run or a later one, are recorded;
//! this run's thread replies still without a root are reported.

use std::collections::HashSet;

use ruma::{EventId, OwnedEventId, RoomId, events::relation::RelationType};
use tuwunel_core::Result;
use tuwunel_service::{Services, rooms::timeline::Degraded};

use super::super::{Report, source::Source};

const RELATIONS: &str = "SELECT r.event_id, r.relates_to_id, r.relation_type FROM \
                         event_relations r JOIN events e USING (event_id) WHERE e.room_id = $1";

/// A relating event, the event it relates to, and how.
pub(super) type Relation = (OwnedEventId, OwnedEventId, RelationType);

/// This run's replies appended without their root, each with that root.
#[derive(Default)]
pub(super) struct Orphans(Vec<(OwnedEventId, OwnedEventId)>);

impl Orphans {
	/// Reports the effects `event_id`'s append left out, and keeps it when it
	/// is a reply whose root wasn't in the timeline.
	pub(super) fn note(
		&mut self,
		room_id: &RoomId,
		event_id: &EventId,
		degraded: Degraded,
		report: &mut Report,
	) {
		for e in degraded.effects {
			report.skip(format!(
				"{room_id} event {event_id}: imported without one of its effects: {e}"
			));
		}

		if let Some(root) = degraded.orphaned_from {
			self.0.push((event_id.to_owned(), root));
		}
	}
}

/// Records every relation of the room whose target was appended after it,
/// then reports this run's thread replies left without their root.
pub(super) async fn relate_late(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	orphans: Orphans,
	report: &mut Report,
) -> Result {
	let synapse = relations(source, room_id).await?;
	let thread = RelationType::Thread;
	let relinked: HashSet<OwnedEventId> = services
		.timeline
		.relate_late_children(
			synapse
				.iter()
				.map(|(child, parent, rel_type)| (&**child, &**parent, rel_type))
				.chain(
					orphans
						.0
						.iter()
						.map(|(reply, root)| (&**reply, &**root, &thread)),
				),
		)
		.await?
		.into_iter()
		.collect();

	for (reply, root) in orphans.0 {
		if !relinked.contains(&reply) {
			report.skip(format!(
				"{room_id} event {reply}: its thread root {root} is not in the timeline, so it \
				 was imported as a plain message"
			));
			Report::count(&mut report.orphan_thread_replies);
		}
	}

	Ok(())
}

/// The room's relations Synapse recorded; rows with an invalid event ID are
/// passed over.
pub(super) async fn relations(source: &Source, room_id: &RoomId) -> Result<Vec<Relation>> {
	let rows = source
		.rows(RELATIONS, &[&room_id.as_str()])
		.await?;

	Ok(rows
		.iter()
		.filter_map(|row| {
			let child = OwnedEventId::try_from(row.get::<_, &str>(0)).ok()?;
			let parent = OwnedEventId::try_from(row.get::<_, &str>(1)).ok()?;

			Some((child, parent, row.get::<_, &str>(2).into()))
		})
		.collect())
}
