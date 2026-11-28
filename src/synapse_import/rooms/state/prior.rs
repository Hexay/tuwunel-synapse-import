//! The state before a membership event that the groups can't give: a group
//! the state compressor rewrote, so its parent is gone, after a prev event
//! with no group (an outlier). The auth rules make a member event cite its
//! target's membership before it whenever there was one, so its auth events
//! name the one entry the group after it changed.

use ruma::events::TimelineEventType;
use tuwunel_core::Result;
use tuwunel_matrix::{Event as _, PduEvent};
use tuwunel_service::{
	Services,
	rooms::short::{ShortEventId, ShortStateKey},
};

use super::{Before, StateGroups};

impl StateGroups {
	/// `chosen` if the groups gave it; else `None` for any other event, or
	/// when an auth event isn't stored.
	pub(super) async fn or_member_before(
		&mut self,
		chosen: Option<Before>,
		services: &Services,
		pdu: &PduEvent,
		after: i64,
		key: ShortStateKey,
	) -> Result<Option<Before>> {
		if chosen.is_some() || *pdu.kind() != TimelineEventType::RoomMember {
			return Ok(chosen);
		}

		let Some(prior) = prior_membership(services, pdu).await else {
			return Ok(None);
		};

		self.with_value(after, key, prior)
			.map(|state| Some(Before::Computed(state)))
	}
}

/// The target's membership event among `pdu`'s auth events, `Some(None)` when
/// none is.
async fn prior_membership(services: &Services, pdu: &PduEvent) -> Option<Option<ShortEventId>> {
	for auth in pdu.auth_events() {
		let event = services.timeline.get_pdu(auth).await.ok()?;
		if *event.kind() == TimelineEventType::RoomMember && event.state_key() == pdu.state_key()
		{
			return Some(Some(
				services
					.short
					.get_or_create_shorteventid(auth)
					.await,
			));
		}
	}

	Some(None)
}
