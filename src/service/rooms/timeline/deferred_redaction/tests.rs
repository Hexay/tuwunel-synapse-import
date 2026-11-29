use ruma::{CanonicalJsonObject, event_id, room_id, user_id};
use serde_json::{from_value, json};
use tuwunel_core::{Result, config::Figment};
use tuwunel_matrix::{
	event::Event,
	pdu::{PduCount, PduId, RawPduId},
};

use super::super::tests::{invite, redact};
use crate::test_utils::{fixture, pdu_json};

#[tokio::test]
async fn a_backfilled_event_takes_the_redaction_that_came_first() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let timeline = &services.timeline;
	let room = room_id!("!deferred:localhost");
	let creator = user_id!("@creator:localhost");
	let target = event_id!("$later:localhost");

	invite(services, room, creator, user_id!("@member:localhost")).await?;
	let state_lock = services.state.mutex.lock(room).await;
	let content = json!({ "redacts": target });
	let redaction = redact(services, room, creator, target, content, &state_lock).await?;
	drop(state_lock);
	assert_eq!(timeline.deferred_redaction(target).await, Some(redaction));

	// As backfill stores it, at a count of its own.
	let shortroomid = services.short.get_shortroomid(room).await?;
	let message = json!({ "msgtype": "m.text", "body": "redacted before it arrived" });
	let pdu: CanonicalJsonObject =
		from_value(pdu_json(target, room, creator, "m.room.message", &message))?;
	let pdu_id: RawPduId = PduId {
		shortroomid,
		count: PduCount::Backfilled(-1),
	}
	.into();
	timeline.prepend_backfill_pdu(&pdu_id, room, target, 1, &pdu);
	timeline
		.apply_deferred_redaction(room, shortroomid, target)
		.await?;

	assert!(timeline.get_pdu(target).await?.is_redacted());
	assert_eq!(timeline.deferred_redaction(target).await, None, "applied once");

	Ok(())
}
