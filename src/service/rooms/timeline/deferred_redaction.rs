//! Redactions of events this server lacks. `redact_pdu` has nothing to apply
//! one to then, so it is kept under its target's ID, and applied when backfill
//! (or a mid-history gap's fill, `gap.rs`) stores the target. Only the latest
//! redaction of an event is kept.

#[cfg(test)]
mod tests;

use ruma::{EventId, OwnedEventId, RoomId};
use tuwunel_core::{Result, debug, implement};
use tuwunel_matrix::event::Event;

use crate::rooms::short::ShortRoomId;

/// Keeps `redaction` for `target`, which is not in the timeline.
#[implement(super::Service)]
pub fn defer_redaction(&self, target: &EventId, redaction: &EventId) {
	self.db
		.eventid_deferredredaction
		.insert(target, redaction);
}

/// The redaction kept for `target`, if any.
#[implement(super::Service)]
pub async fn deferred_redaction(&self, target: &EventId) -> Option<OwnedEventId> {
	let handle = self
		.db
		.eventid_deferredredaction
		.get(target)
		.await
		.ok()?;

	std::str::from_utf8(&handle)
		.ok()
		.and_then(|id| OwnedEventId::try_from(id).ok())
}

/// Applies the redaction kept for `event_id`, just stored in `room_id`'s
/// timeline, when its sender may redact it, as the importer judges a late
/// redaction. The kept row goes either way.
#[implement(super::Service)]
#[tracing::instrument(skip(self), level = "debug")]
pub(super) async fn apply_deferred_redaction(
	&self,
	room_id: &RoomId,
	shortroomid: ShortRoomId,
	event_id: &EventId,
) -> Result {
	let Some(redaction_id) = self.deferred_redaction(event_id).await else {
		return Ok(());
	};

	let state_lock = self.services.state.mutex.lock(room_id).await;
	self.db.eventid_deferredredaction.remove(event_id);

	let Ok(redaction) = self.get_pdu(&redaction_id).await else {
		return Ok(());
	};

	let may_redact = redaction.room_id() == room_id
		&& self
			.services
			.state_accessor
			.user_can_redact(event_id, redaction.sender(), room_id, true)
			.await
			.unwrap_or(false);

	if !may_redact {
		debug!(%redaction_id, "Kept redaction no longer applies");
		return Ok(());
	}

	let adopts = self
		.redact_pdu(event_id, &redaction, shortroomid, &state_lock)
		.await?;

	if adopts {
		self.services
			.threads
			.adopt_replies(event_id)
			.await?;
	}

	Ok(())
}
