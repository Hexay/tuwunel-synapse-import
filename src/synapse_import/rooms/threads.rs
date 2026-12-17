//! Thread replies imported before, or without, their root.
//!
//! An imported reply whose root isn't in the timeline is appended as a plain
//! message: Synapse keeps replies whose root it purged, rejected, soft-failed,
//! holds only as an outlier or in another room, and depth order can put a
//! root after its reply. Once a room's events are all in, the replies whose
//! root has since been appended, by this run or a later one, are threaded;
//! this run's others are reported.

use std::collections::HashSet;

use ruma::{EventId, OwnedEventId, RoomId};
use tuwunel_core::Result;
use tuwunel_service::{Services, rooms::timeline::Degraded};

use super::super::{Report, source::Source};

const THREAD_REPLIES: &str = "SELECT r.event_id, r.relates_to_id FROM event_relations r JOIN \
                              events e USING (event_id) WHERE e.room_id = $1 AND \
                              r.relation_type = 'm.thread'";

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

/// Threads every reply of the room whose root was appended after it, then
/// reports this run's replies left without their root.
pub(super) async fn thread_late(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	orphans: Orphans,
	report: &mut Report,
) -> Result {
	let synapse = thread_replies(source, room_id).await?;
	let relinked: HashSet<OwnedEventId> = services
		.timeline
		.thread_late_replies(
			synapse
				.iter()
				.chain(&orphans.0)
				.map(|(reply, root)| (&**reply, &**root)),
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

/// The room's thread replies Synapse recorded, each with its root; rows with
/// an invalid event ID are passed over.
pub(super) async fn thread_replies(
	source: &Source,
	room_id: &RoomId,
) -> Result<Vec<(OwnedEventId, OwnedEventId)>> {
	let rows = source
		.rows(THREAD_REPLIES, &[&room_id.as_str()])
		.await?;

	Ok(rows
		.iter()
		.filter_map(|row| {
			let reply = OwnedEventId::try_from(row.get::<_, &str>(0)).ok()?;
			let root = OwnedEventId::try_from(row.get::<_, &str>(1)).ok()?;

			Some((reply, root))
		})
		.collect())
}
