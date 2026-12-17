//! An imported reply whose root can't hold its thread is orphaned whatever the
//! reason, so the importer reports it however the rooms were ordered.

use ruma::{event_id, room_id};
use serde_json::json;
use tuwunel_core::{Result, config::Figment};

use super::{super::RootGap, creator, degraded::imported, event, invite, member, reply};
use crate::test_utils::fixture;

#[tokio::test]
async fn a_root_that_holds_no_thread_orphans_its_reply() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let services = &fixture.services;
	let (room, other) = (room_id!("!roots:localhost"), room_id!("!elsewhere:localhost"));

	invite(services, room, creator(), member()).await?;
	invite(services, other, creator(), member()).await?;

	let message = json!({ "msgtype": "m.text", "body": "root" });
	imported(services, event(other, "away", "m.room.message", None, message.clone())).await?;
	imported(services, event(room, "home", "m.room.message", None, message)).await?;
	imported(services, reply(room, "nested", "$home:localhost")).await?;

	let topic = json!({ "topic": "a state event" });
	imported(services, event(room, "topic", "m.room.topic", Some(""), topic)).await?;

	let roots = [
		(event_id!("$away:localhost"), RootGap::OtherRoom),
		(event_id!("$nested:localhost"), RootGap::NotARoot),
		(event_id!("$topic:localhost"), RootGap::NotARoot),
		(event_id!("$gone:localhost"), RootGap::Absent),
	];

	for (i, (root, gap)) in roots.into_iter().enumerate() {
		let orphan = reply(room, &format!("orphan{i}"), root.as_str());
		let degraded = imported(services, orphan).await?;
		assert_eq!(degraded.orphaned_from.as_deref(), Some(root), "{gap:?}");
		assert_eq!(
			services
				.timeline
				.thread_root_gap(root, room)
				.await?,
			Some(gap)
		);
	}

	let home = event_id!("$home:localhost");
	let threaded = imported(services, reply(room, "threaded", home.as_str())).await?;
	assert!(threaded.orphaned_from.is_none() && threaded.effects.is_empty());
	assert_eq!(
		services
			.timeline
			.thread_root_gap(home, room)
			.await?,
		None
	);

	Ok(())
}
