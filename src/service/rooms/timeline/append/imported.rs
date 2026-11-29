use std::iter;

use ruma::CanonicalJsonObject;
use tuwunel_core::{Result, implement, validated};
use tuwunel_matrix::pdu::{PduCount, PduEvent, PduId, RawPduId};

use super::super::RoomMutexGuard;

/// Whether an appended event is new here, or history imported from another
/// server whose notifications, deliveries and commands already happened there.
#[derive(Clone, Copy)]
pub(super) enum Delivery {
	Live,
	Imported,
}

impl Delivery {
	pub(super) const fn is_live(self) -> bool { matches!(self, Self::Live) }
}

/// Persists an event from history imported from another server.
///
/// It is stored and indexed like [`Self::append_pdu`]: state cache and joined
/// counts, search, threads, relations, redactions, sticky events still within
/// their lifetime and `unsigned.prev_content`. What already happened on the
/// origin server is skipped: push notifications, unread counts and badges,
/// appservice transactions, admin commands, invite auto-accept, the sender's
/// read marker and forward extremities.
///
/// The caller keeps the room's current state in step with each append, since
/// redaction checks and stripped invite state read it; sets the forward
/// extremities once after the room's last event; and imports receipts
/// separately.
///
/// Membership events still run the live side effects in
/// `state_cache::update_membership`: a push badge refresh on leave, tags and
/// `m.direct` copied from a predecessor room on first join, and
/// `forget_forced_upon_leave`. They are moot when history is imported before
/// pushers and account data, which then overwrite what was copied.
#[implement(super::super::Service)]
#[tracing::instrument(
	name = "append_imported",
	level = "debug",
	skip_all,
	ret(Debug)
)]
pub async fn append_imported_pdu<'a>(
	&'a self,
	pdu: &'a PduEvent,
	pdu_json: CanonicalJsonObject,
	state_lock: &'a RoomMutexGuard,
) -> Result<RawPduId> {
	self.append_pdu_as(pdu, pdu_json, iter::empty(), None, state_lock, Delivery::Imported)
		.await
}

/// Persists an event of imported history older than every event of the room,
/// as `backfill_pdu` stores what federation backfills: numbered below each
/// PDU before it, so a caller prepends newest first.
#[implement(super::super::Service)]
#[tracing::instrument(
	name = "prepend_imported",
	level = "debug",
	skip_all,
	ret(Debug)
)]
pub async fn prepend_imported_pdu(
	&self,
	pdu: &PduEvent,
	pdu_json: &CanonicalJsonObject,
) -> Result<RawPduId> {
	let shortroomid = self
		.services
		.short
		.get_shortroomid(&pdu.room_id)
		.await?;

	let insert_lock = self.mutex_insert.lock(&pdu.room_id).await;
	let count: i64 = (*self.services.globals.next_count()).try_into()?;
	let pdu_id: RawPduId = PduId {
		shortroomid,
		count: PduCount::Backfilled(validated!(0 - count)),
	}
	.into();

	self.prepend_backfill_pdu(
		&pdu_id,
		&pdu.room_id,
		&pdu.event_id,
		u64::from(pdu.origin_server_ts),
		pdu_json,
	);
	drop(insert_lock);

	self.index_backfilled_pdu(shortroomid, &pdu_id, pdu);
	Ok(pdu_id)
}
