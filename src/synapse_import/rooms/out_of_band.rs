//! Memberships in rooms this server isn't in: invites from other servers and
//! our users' knocks on theirs. Synapse keeps each as an outlier event, with
//! the stripped room state the client is shown in its `unsigned`, and the
//! membership in `local_current_membership`; no current state covers them.

use ruma::{
	EventId, OwnedRoomId, OwnedServerName, RoomId,
	events::{
		AnyStrippedStateEvent,
		room::member::{MembershipState, RoomMemberEventContent},
	},
	serde::Raw,
};
use serde_json::{Map, Value};
use tuwunel_core::{Result, err};
use tuwunel_matrix::{Event as _, PduCount};
use tuwunel_service::{Services, rooms::state_cache::MembershipUpdate};

use super::super::{
	Report,
	source::{Row, Source, user_id},
};

/// Local memberships that aren't part of any current state Synapse holds.
pub(crate) const OUT_OF_BAND: &str =
	"SELECT l.room_id, l.user_id, l.membership, l.event_id, j.json FROM \
	 local_current_membership l JOIN event_json j USING (event_id) WHERE l.membership IN \
	 ('invite', 'knock') AND NOT EXISTS (SELECT 1 FROM current_state_events c WHERE c.event_id \
	 = l.event_id) ORDER BY 1, 2";

/// Our users' memberships in rooms this server isn't in that are no longer
/// an invite or a knock: rejected, withdrawn or retracted.
pub(crate) const ENDED: &str = "SELECT l.room_id, l.user_id FROM local_current_membership l \
                                WHERE l.membership NOT IN ('invite', 'knock') AND NOT EXISTS \
                                (SELECT 1 FROM current_state_events c WHERE c.room_id = \
                                l.room_id) ORDER BY 1, 2";

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	end_stale(services, source, report).await?;
	for row in source.rows(OUT_OF_BAND, &[]).await? {
		let what = format!(
			"{} of {} to {}",
			row.get::<_, &str>(2),
			row.get::<_, &str>(1),
			row.get::<_, &str>(0)
		);

		if report
			.keep(what, import_one(services, &row).await)
			.is_some()
		{
			Report::count(&mut report.out_of_band);
			report.delta_room(row.get(0));
		}
	}

	Ok(())
}

async fn import_one(services: &Services, row: &Row) -> Result {
	let room_id = OwnedRoomId::try_from(row.get::<_, &str>(0)).map_err(|e| err!("{e}"))?;
	let user_id = user_id(row, 1)?;
	let event_id = <&EventId>::try_from(row.get::<_, &str>(3)).map_err(|e| err!("{e}"))?;
	let (membership, field) = match row.get::<_, &str>(2) {
		| "invite" => (MembershipState::Invite, "invite_room_state"),
		| _ => (MembershipState::Knock, "knock_room_state"),
	};

	let pdu = services
		.timeline
		.get_outlier_pdu(event_id)
		.await
		.map_err(|_| err!("its event {event_id} wasn't imported"))?;

	let json: Value =
		serde_json::from_str(row.get(4)).map_err(|e| err!("Synapse stored invalid JSON: {e}"))?;

	let mut state: Vec<Raw<AnyStrippedStateEvent>> = stripped_state(&json, field)
		.into_iter()
		.filter(|event| {
			event.get("type").and_then(Value::as_str) != Some("m.room.member")
				|| event.get("state_key").and_then(Value::as_str) != Some(user_id.as_str())
		})
		.filter_map(|event| Raw::new(&event).ok().map(Raw::cast_unchecked))
		.collect();

	state.push(pdu.to_format());

	let invite_via: Option<Vec<OwnedServerName>> = (membership == MembershipState::Invite)
		.then(|| vec![pdu.sender().server_name().to_owned()]);

	let count = services.globals.next_count();
	services
		.state_cache
		.update_membership(MembershipUpdate {
			room_id: &room_id,
			user_id: &user_id,
			membership_event: RoomMemberEventContent::new(membership),
			sender: pdu.sender(),
			last_state: Some(state),
			invite_event: invite_via.is_some().then_some(event_id),
			invite_via,
			update_joined_count: true,
			replaced_join: None,
			count: PduCount::Normal(*count),
		})
		.await
}

/// An invite or knock an earlier run (a shadow) imported that has since ended
/// in Synapse: no room state covers it, so only this resets it.
async fn end_stale(services: &Services, source: &Source, report: &mut Report) -> Result {
	for row in source.rows(ENDED, &[]).await? {
		let (Ok(room_id), Ok(user_id)) =
			(<&RoomId>::try_from(row.get::<_, &str>(0)), user_id(&row, 1))
		else {
			continue;
		};

		if !services
			.state_cache
			.is_invited(&user_id, room_id)
			.await
			&& !services
				.state_cache
				.is_knocked(&user_id, room_id)
				.await
		{
			continue;
		}

		let count = services.globals.next_count();
		services
			.state_cache
			.update_membership(MembershipUpdate {
				room_id,
				user_id: &user_id,
				membership_event: RoomMemberEventContent::new(MembershipState::Leave),
				sender: &user_id,
				last_state: None,
				invite_event: None,
				invite_via: None,
				update_joined_count: true,
				replaced_join: None,
				count: PduCount::Normal(*count),
			})
			.await?;

		report
			.pruned
			.push(format!("{user_id} invite or knock in {room_id}"));
		report.delta_room(room_id.as_str());
	}

	Ok(())
}

/// The stripped form clients are shown: Synapse may hold full PDUs here
/// (MSC4311), of which a client sees only these four fields.
pub(super) fn stripped_state(json: &Value, field: &str) -> Vec<Map<String, Value>> {
	json.get("unsigned")
		.and_then(|unsigned| unsigned.get(field))
		.and_then(Value::as_array)
		.into_iter()
		.flatten()
		.filter_map(|event| {
			let event = event.as_object()?;
			Some(
				["type", "state_key", "content", "sender"]
					.into_iter()
					.filter_map(|key| Some((key.to_owned(), event.get(key)?.clone())))
					.collect(),
			)
		})
		.collect()
}
