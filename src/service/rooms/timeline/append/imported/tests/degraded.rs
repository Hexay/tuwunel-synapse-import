use futures::StreamExt;
use ruma::{EventId, RoomId, api::Direction, event_id, events::relation::RelationType, room_id};
use serde_json::{Value, from_value, json, to_value};
use tuwunel_core::{Result, config::Figment};
use tuwunel_matrix::{
	Event as _,
	pdu::{PduEvent, PduId},
};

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

/// An edit, a reaction and a reference appended before their target, as depth
/// order puts them, are related once it is in; the edit is its newest.
#[tokio::test]
async fn a_late_target_gets_its_earlier_relations() -> Result {
	let config = Figment::new().merge(("rooms.relations.bundle_edits", true));
	let Some(fixture) = fixture(config).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let room = room_id!("!lateedit:localhost");
	let target = event_id!("$target:localhost");
	let children = [
		(event_id!("$edit:localhost"), RelationType::Replacement),
		(event_id!("$reaction:localhost"), RelationType::Annotation),
		(event_id!("$reference:localhost"), RelationType::Reference),
	];

	invite(services, room, creator(), member()).await?;

	let edit = json!({
		"msgtype": "m.text", "body": "* edited",
		"m.new_content": { "msgtype": "m.text", "body": "edited" },
		"m.relates_to": { "rel_type": "m.replace", "event_id": target },
	});
	imported(services, event(room, "edit", "m.room.message", None, edit)).await?;

	let reaction =
		json!({ "m.relates_to": { "rel_type": "m.annotation", "event_id": target, "key": "x" } });
	imported(services, event(room, "reaction", "m.reaction", None, reaction)).await?;

	let reference = json!({
		"msgtype": "m.text", "body": "see",
		"m.relates_to": { "rel_type": "m.reference", "event_id": target },
	});
	imported(services, event(room, "reference", "m.room.message", None, reference)).await?;

	let message = json!({ "msgtype": "m.text", "body": "target" });
	imported(services, event(room, "target", "m.room.message", None, message)).await?;
	assert!(related(services, target).await?.is_empty(), "nothing relates it on append");

	let triples: Vec<_> = children
		.iter()
		.map(|(child, rel_type)| (*child, target, rel_type))
		.collect();

	let relinked = relate(services, room, &triples).await?;
	assert_eq!(relinked.len(), 3, "{relinked:?}");

	let mut listed = related(services, target).await?;
	listed.sort();
	assert_eq!(listed, ["$edit:localhost", "$reaction:localhost", "$reference:localhost"]);

	let pdu = services.timeline.get_pdu(target).await?;
	let bundled = services
		.pdu_metadata
		.bundle_aggregations(creator(), pdu)
		.await;

	let bundled = to_value(bundled)?;
	assert_eq!(
		bundled["unsigned"]["m.relations"]["m.replace"]["event_id"],
		json!("$edit:localhost")
	);

	Ok(())
}

pub(super) async fn imported(services: &Services, event: Value) -> Result<Degraded> {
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
	let thread = RelationType::Thread;
	let triples: Vec<_> = pairs
		.iter()
		.map(|&(reply, root)| (reply, root, &thread))
		.collect();

	relate(services, room, &triples).await
}

async fn relate(
	services: &Services,
	room: &RoomId,
	children: &[(&EventId, &EventId, &RelationType)],
) -> Result<Vec<String>> {
	let _state_lock = services.state.mutex.lock(room).await;
	let relinked = services
		.timeline
		.relate_late_children(children.iter().copied())
		.await?;

	Ok(relinked.iter().map(ToString::to_string).collect())
}

/// The events related to `target` by any relation row.
async fn related(services: &Services, target: &EventId) -> Result<Vec<String>> {
	let PduId { shortroomid, count } = services.timeline.get_pdu_id(target).await?.into();

	Ok(services
		.pdu_metadata
		.get_relations(shortroomid, count, None, Direction::Forward, None)
		.map(|(_, pdu)| pdu.event_id().to_string())
		.collect::<Vec<_>>()
		.await)
}

async fn thread(services: &Services, root: &EventId) -> Result<Value> {
	let pdu_id = services.timeline.get_pdu_id(root).await?;
	let pdu = services
		.timeline
		.get_pdu_json_from_id(&pdu_id)
		.await?;

	Ok(to_value(pdu)?["unsigned"]["m.relations"]["m.thread"].clone())
}
