//! Imported events whose data defeats one of the append's effects are still
//! appended. These compile against the append's older signature too, so they
//! serve as their own negative control on a tree without the fix.

use ruma::{
	CanonicalJsonObject, RoomId, UserId, event_id,
	events::{StateEventType, room::member::MembershipState},
	room_id,
	serde::Raw,
	user_id,
};
use serde_json::{Value, from_value, json};
use tuwunel_core::{Result, config::Figment};
use tuwunel_matrix::{
	Event as _,
	pdu::{PduBuilder, PduEvent},
};

use super::super::super::tests::invite;
use crate::{Services, test_utils::fixture};

mod degraded;
mod roots;

fn creator() -> &'static UserId { user_id!("@creator:localhost") }

fn member() -> &'static UserId { user_id!("@member:localhost") }

#[tokio::test]
async fn an_imported_reply_without_its_root_is_appended() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!orphan:localhost");

	invite(services, room, creator(), member()).await?;
	import(services, reply(room, "reply", "$purged:localhost")).await?;

	services
		.timeline
		.get_pdu_id(event_id!("$reply:localhost"))
		.await?;

	Ok(())
}

#[tokio::test]
async fn a_live_reply_without_its_root_still_fails() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!live:localhost");

	invite(services, room, creator(), member()).await?;

	let content = reply(room, "unused", "$purged:localhost")["content"].clone();
	let builder = PduBuilder {
		content: Raw::new(&from_value(content)?)?,
		..PduBuilder::default()
	};

	let state_lock = services.state.mutex.lock(room).await;
	let appended = services
		.timeline
		.build_and_append_pdu(builder, creator(), room, &state_lock)
		.await;

	let error = appended.expect_err("a live reply to a missing root is refused");
	assert!(
		error
			.to_string()
			.contains("Invalid event_id in thread message"),
		"{error}"
	);

	Ok(())
}

#[tokio::test]
async fn an_imported_redaction_of_the_create_event_leaves_it() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!redact:localhost");

	invite(services, room, creator(), member()).await?;

	let create = services
		.state_accessor
		.room_state_get_id(room, &StateEventType::RoomCreate, "")
		.await?;

	let redaction =
		event(room, "redaction", "m.room.redaction", None, json!({ "redacts": create }));
	import(services, redaction).await?;

	assert!(
		!services
			.timeline
			.get_pdu(&create)
			.await?
			.is_redacted()
	);
	services
		.timeline
		.get_pdu_id(event_id!("$redaction:localhost"))
		.await?;

	Ok(())
}

#[tokio::test]
async fn an_imported_member_with_an_invalid_user_id_is_appended() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!member:localhost");

	invite(services, room, creator(), member()).await?;

	let join = json!({ "membership": "join" });
	import(services, event(room, "badkey", "m.room.member", Some("@a:bad host!"), join)).await?;

	services
		.timeline
		.get_pdu_id(event_id!("$badkey:localhost"))
		.await?;

	Ok(())
}

#[tokio::test]
async fn an_imported_join_with_a_numeric_displayname_still_joins() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!displayname:localhost");

	invite(services, room, creator(), member()).await?;

	let join = json!({ "membership": "join", "displayname": 5 });
	import(services, event(room, "join", "m.room.member", Some(member().as_str()), join)).await?;

	assert_eq!(
		services
			.state_cache
			.user_membership(member(), room)
			.await,
		Some(MembershipState::Join)
	);

	Ok(())
}

#[tokio::test]
async fn an_imported_message_with_a_numeric_body_is_appended() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!body:localhost");

	invite(services, room, creator(), member()).await?;

	let message = json!({ "msgtype": "m.text", "body": 123 });
	import(services, event(room, "numeric", "m.room.message", None, message)).await?;

	services
		.timeline
		.get_pdu_id(event_id!("$numeric:localhost"))
		.await?;

	Ok(())
}

async fn import(services: &Services, event: Value) -> Result {
	let pdu: PduEvent = from_value(event.clone())?;
	let json: CanonicalJsonObject = from_value(event)?;
	let state_lock = services.state.mutex.lock(&pdu.room_id).await;

	services
		.timeline
		.append_imported_pdu(&pdu, json, &state_lock)
		.await
		.map(drop)
}

fn reply(room: &RoomId, name: &str, root: &str) -> Value {
	let thread = json!({ "rel_type": "m.thread", "event_id": root });
	let content = json!({ "msgtype": "m.text", "body": name, "m.relates_to": thread });

	event(room, name, "m.room.message", None, content)
}

/// An unsigned event `$<name>:localhost`; appending checks neither hashes nor
/// signatures.
fn event(
	room: &RoomId,
	name: &str,
	kind: &str,
	state_key: Option<&str>,
	content: Value,
) -> Value {
	let mut event = json!({
		"type": kind,
		"event_id": format!("${name}:localhost"),
		"room_id": room,
		"sender": creator(),
		"origin_server_ts": 1,
		"depth": 1,
		"hashes": { "sha256": "hash" },
		"prev_events": [],
		"auth_events": [],
	});

	event["content"] = content;
	if let Some(state_key) = state_key {
		event["state_key"] = json!(state_key);
	}

	event
}
