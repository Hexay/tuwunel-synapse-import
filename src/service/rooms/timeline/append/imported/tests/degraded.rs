use ruma::{EventId, RoomId, event_id, room_id};
use serde_json::{Value, from_value, json, to_value};
use tuwunel_core::{Result, config::Figment};
use tuwunel_matrix::pdu::PduEvent;

use super::{creator, event, invite, member, reply};
use crate::{Services, rooms::timeline::Degraded, test_utils::fixture};

#[tokio::test]
async fn degraded_names_what_was_left_out() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!degraded:localhost");

	invite(services, room, creator(), member()).await?;

	let orphan = imported(services, reply(room, "reply", "$purged:localhost")).await?;
	assert_eq!(orphan.orphaned_from.as_deref(), Some(event_id!("$purged:localhost")));
	assert!(orphan.effects.is_empty(), "{:?}", orphan.effects);

	let body = json!({ "msgtype": "m.text", "body": 123 });
	let body = imported(services, event(room, "numeric", "m.room.message", None, body)).await?;
	assert_eq!(body.effects.len(), 1, "{:?}", body.effects);

	let join = json!({ "membership": "join", "displayname": 5 });
	let join = event(room, "join", "m.room.member", Some(member().as_str()), join);
	let join = imported(services, join).await?;
	assert!(
		join.effects[0]
			.to_string()
			.contains("only its membership"),
		"{:?}",
		join.effects
	);

	let clean = json!({ "msgtype": "m.text", "body": "fine" });
	let clean = imported(services, event(room, "clean", "m.room.message", None, clean)).await?;
	assert!(clean.orphaned_from.is_none() && clean.effects.is_empty());

	Ok(())
}

/// A reply appended before its root, as depth order or a later run puts it,
/// is threaded once the root is in, and the thread's newest reply stays its
/// latest.
#[tokio::test]
async fn a_late_root_threads_its_earlier_replies() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!late:localhost");
	let (early, root, later) = (
		event_id!("$early:localhost"),
		event_id!("$root:localhost"),
		event_id!("$later:localhost"),
	);

	invite(services, room, creator(), member()).await?;

	let degraded = imported(services, reply(room, "early", root.as_str())).await?;
	assert_eq!(degraded.orphaned_from.as_deref(), Some(root));

	let message = json!({ "msgtype": "m.text", "body": "root" });
	imported(services, event(room, "root", "m.room.message", None, message)).await?;
	imported(services, reply(room, "later", root.as_str())).await?;
	assert_eq!(thread(services, root).await?["count"], 1);

	let pairs = [(early, root), (later, root)];
	let relinked = relink(services, room, &pairs).await?;
	assert_eq!(relinked, [early.as_str()], "the reply threaded on its append is passed over");

	let summary = thread(services, root).await?;
	assert_eq!(
		(&summary["count"], &summary["latest_event"]["event_id"]),
		(&json!(2), &json!(later))
	);

	relink(services, room, &pairs).await?;
	assert_eq!(thread(services, root).await?["count"], 2, "a second run counts nothing twice");

	Ok(())
}

#[tokio::test]
async fn a_root_in_another_room_is_left() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let (room, other) = (room_id!("!here:localhost"), room_id!("!there:localhost"));
	let (reply_id, root) = (event_id!("$away:localhost"), event_id!("$elsewhere:localhost"));

	invite(services, room, creator(), member()).await?;
	invite(services, other, creator(), member()).await?;
	imported(services, reply(room, "away", root.as_str())).await?;

	let message = json!({ "msgtype": "m.text", "body": "root" });
	imported(services, event(other, "elsewhere", "m.room.message", None, message)).await?;

	assert!(
		relink(services, room, &[(reply_id, root)])
			.await?
			.is_empty()
	);
	assert_eq!(thread(services, root).await?, Value::Null);

	Ok(())
}

async fn imported(services: &Services, event: Value) -> Result<Degraded> {
	let pdu: PduEvent = from_value(event.clone())?;
	let state_lock = services.state.mutex.lock(&pdu.room_id).await;
	let (_, degraded) = services
		.timeline
		.append_imported_pdu(&pdu, from_value(event)?, &state_lock)
		.await?;

	Ok(degraded)
}

async fn relink(
	services: &Services,
	room: &RoomId,
	pairs: &[(&EventId, &EventId)],
) -> Result<Vec<String>> {
	let _state_lock = services.state.mutex.lock(room).await;
	let relinked = services
		.timeline
		.thread_late_replies(pairs.iter().copied())
		.await?;

	Ok(relinked.iter().map(ToString::to_string).collect())
}

async fn thread(services: &Services, root: &EventId) -> Result<Value> {
	let pdu_id = services.timeline.get_pdu_id(root).await?;
	let pdu = services
		.timeline
		.get_pdu_json_from_id(&pdu_id)
		.await?;

	Ok(to_value(pdu)?["unsigned"]["m.relations"]["m.thread"].clone())
}
