use std::{collections::BTreeSet, iter};

use ruma::{
	CanonicalJsonObject, EventId, OwnedEventId,
	events::{
		relation::RelationType,
		room::member::{MembershipState, RoomMemberEventContent},
	},
};
use serde::Deserialize;
use tuwunel_core::{Error, Result, err, implement, utils::result::NotFound, validated};
use tuwunel_matrix::{
	event::Event,
	pdu::{PduCount, PduEvent, PduId, RawPduId},
};

use super::super::RoomMutexGuard;

#[cfg(test)]
mod tests;

/// Whether an appended event is new here, or history imported from another
/// server whose notifications, deliveries and commands already happened there.
#[derive(Clone, Copy)]
pub(super) enum Delivery {
	Live,
	Imported,
}

/// What an imported event's append left undone because of the event's data,
/// for the importer to report. A live append fails instead.
#[derive(Debug, Default)]
pub struct Degraded {
	/// The thread root it replies to, which wasn't in the timeline, so it was
	/// appended as a plain message.
	pub orphaned_from: Option<OwnedEventId>,

	/// Effects not applied, or applied in part, each with why.
	pub effects: Vec<Error>,
}

#[derive(Deserialize)]
struct ExtractMembership {
	membership: MembershipState,
}

impl Delivery {
	pub(super) const fn is_live(self) -> bool { matches!(self, Self::Live) }

	/// An imported event's effect that failed on its data is set aside in
	/// `degraded`; a live event's, or a storage failure, fails the append.
	pub(super) fn tolerate<T: Default>(
		self,
		result: Result<T>,
		degraded: &mut Degraded,
	) -> Result<T> {
		match result {
			| Err(e) if !self.is_live() && !matches!(e, Error::Io(_)) => {
				degraded.effects.push(e);
				Ok(T::default())
			},
			| result => result,
		}
	}

	/// A member event's content. An imported one whose other fields don't
	/// parse keeps its membership alone, so the member still counts.
	pub(super) fn member_content(
		self,
		pdu: &PduEvent,
		degraded: &mut Degraded,
	) -> Result<RoomMemberEventContent> {
		match pdu.get_content::<RoomMemberEventContent>() {
			| Err(e) if !self.is_live() => {
				let ExtractMembership { membership } = pdu.get_content()?;
				degraded
					.effects
					.push(err!("member content: {e}; only its membership was recorded"));

				Ok(RoomMemberEventContent::new(membership))
			},
			| content => content,
		}
	}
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
/// An effect the event's own data defeats, such as a thread reply whose root
/// isn't in the timeline, is left out and returned in [`Degraded`] rather than
/// failing the append; only a storage failure does.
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
) -> Result<(RawPduId, Degraded)> {
	self.append_pdu_as(pdu, pdu_json, iter::empty(), None, state_lock, Delivery::Imported)
		.await
}

/// Records a thread reply as `add_to_thread` does. An imported reply whose
/// root isn't in the timeline stays a plain message, its root noted in
/// `degraded` for [`Self::relate_late_children`].
#[implement(super::super::Service)]
pub(super) async fn add_thread_reply(
	&self,
	root: &EventId,
	pdu_id: RawPduId,
	pdu: &PduEvent,
	delivery: Delivery,
	degraded: &mut Degraded,
) -> Result {
	if !delivery.is_live() && self.get_pdu_id(root).await.is_not_found() {
		degraded.orphaned_from = Some(root.to_owned());
		return Ok(());
	}

	let added = self
		.services
		.threads
		.add_to_thread(root, pdu_id, pdu)
		.await;

	delivery.tolerate(added, degraded)
}

/// Relates imported events appended before the event they relate to, once
/// that parent is in the timeline: later by depth, or by a later run.
///
/// Each such child gets the relation row its append couldn't record, an edit
/// or reference its typed row too; then every reply of a late thread root is
/// recorded again, oldest first, as `threads::adopt_replies` does. A pair
/// whose parent is in another room, or was prepended below the child, is
/// passed over, so a child related on its append never is. Returns the
/// children relinked to their parent.
#[implement(super::super::Service)]
pub async fn relate_late_children<'a, Children>(
	&self,
	children: Children,
) -> Result<Vec<OwnedEventId>>
where
	Children: IntoIterator<Item = (&'a EventId, &'a EventId, &'a RelationType)>,
{
	let mut roots = BTreeSet::new();
	let mut relinked = Vec::new();
	for (child, parent, rel_type) in children {
		let (Some(child_id), Some(parent_id)) = (
			self.get_pdu_id(child).await.optional()?,
			self.get_pdu_id(parent).await.optional()?,
		) else {
			continue;
		};

		let (PduCount::Normal(child_count), PduCount::Normal(parent_count)) =
			(child_id.pdu_count(), parent_id.pdu_count())
		else {
			continue;
		};

		if child_id.shortroomid() != parent_id.shortroomid() || parent_count <= child_count {
			continue;
		}

		self.services
			.pdu_metadata
			.add_relation(child_id.pdu_count(), parent_id.pdu_count());

		match rel_type {
			| RelationType::Thread => {
				roots.insert(parent.to_owned());
			},
			| RelationType::Replacement | RelationType::Reference => {
				let pdu = self.get_pdu_from_id(&child_id).await?;
				let PduId { shortroomid, count } = child_id.into();
				self.services
					.pdu_metadata
					.add_typed_relation(
						shortroomid,
						count,
						parent,
						&pdu,
						rel_type.clone(),
					)
					.await;
			},
			| _ => {},
		}

		relinked.push(child.to_owned());
	}

	for root in &roots {
		self.services.threads.adopt_replies(root).await?;
	}

	Ok(relinked)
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
