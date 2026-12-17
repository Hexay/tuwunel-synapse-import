//! Imported thread replies whose root roots no thread of theirs.

use std::fmt;

use ruma::{EventId, RoomId};
use tuwunel_core::{Result, implement, utils::result::NotFound};
use tuwunel_matrix::{
	event::Event,
	pdu::{PduEvent, RawPduId},
};

use super::{Degraded, Delivery};
use crate::rooms::threads::may_root_thread;

/// Why a reply's thread root can't hold the reply's thread, as `add_to_thread`
/// would leave it unrecorded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RootGap {
	/// Not in the timeline: Synapse purged, rejected or soft-failed it, holds
	/// only an outlier of it, or it isn't appended yet.
	Absent,

	/// In another room's timeline.
	OtherRoom,

	/// A state event or a relation's child, which roots no thread (MSC3440).
	NotARoot,
}

impl fmt::Display for RootGap {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.write_str(match self {
			| Self::Absent => "is not in the timeline",
			| Self::OtherRoom => "is in another room",
			| Self::NotARoot => "is a state event or a relation's child, which roots no thread",
		})
	}
}

/// Records a thread reply as `add_to_thread` does. An imported reply whose
/// root can't hold its thread stays a plain message, its root noted in
/// `degraded` for [`Self::relate_late_children`] and the importer's report.
#[implement(super::super::super::Service)]
pub(in super::super) async fn add_thread_reply(
	&self,
	root: &EventId,
	pdu_id: RawPduId,
	pdu: &PduEvent,
	delivery: Delivery,
	degraded: &mut Degraded,
) -> Result {
	if !delivery.is_live()
		&& self
			.thread_root_gap(root, pdu.room_id())
			.await?
			.is_some()
	{
		degraded.orphaned_from = Some(root.to_owned());
		return Ok(());
	}

	self.services
		.threads
		.add_to_thread(root, pdu_id, pdu)
		.await
}

/// Why `root` can't hold the thread of a reply in `room_id`, or `None` when
/// it can. Only a storage failure errs.
#[implement(super::super::super::Service)]
pub async fn thread_root_gap(&self, root: &EventId, room_id: &RoomId) -> Result<Option<RootGap>> {
	let Some(root_id) = self.get_pdu_id(root).await.optional()? else {
		return Ok(Some(RootGap::Absent));
	};

	let root = self.get_pdu_from_id(&root_id).await?;

	Ok(if root.room_id() != room_id {
		Some(RootGap::OtherRoom)
	} else if !may_root_thread(&root) {
		Some(RootGap::NotARoot)
	} else {
		None
	})
}
