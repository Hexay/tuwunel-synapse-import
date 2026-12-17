use std::collections::HashSet;

use futures::TryStreamExt;
use ruma::{EventId, RoomVersionId, room_id};
use tuwunel_matrix::PduCount;

use super::{
	super::source::TempDb,
	events::{imported, older_than, soft_failed},
	out_of_band::stripped_state,
	redactions::redacted_on_append,
	relations::relations,
	room_version,
};

#[tokio::test]
async fn only_events_from_before_the_shadow_are_older_than_the_room() {
	let db = TempDb::new(
		"older",
		"CREATE TABLE events (event_id TEXT, room_id TEXT, topological_ordering BIGINT, \
		 stream_ordering BIGINT, outlier BOOLEAN, rejection_reason TEXT);
		 CREATE TABLE event_json (event_id TEXT, internal_metadata TEXT);
		 CREATE TABLE event_to_state_groups (event_id TEXT, state_group BIGINT);
		 CREATE TABLE rejections (event_id TEXT);
		 INSERT INTO events VALUES ('$backfilled', '!r:x', 3, -20, 0, NULL),
		   ('$deoutliered', '!r:x', 5, 40, 0, NULL), ('$forked_live', '!r:x', 4, 120, 0, NULL),
		   ('$newer', '!r:x', 12, 121, 0, NULL), ('$outlier', '!r:x', 2, -21, 1, NULL);
		 INSERT INTO event_json SELECT event_id, '{}' FROM events;",
	);

	// The shadow's oldest event in tuwunel is at depth 10; it read positions up to 100.
	let older: Vec<String> = older_than(&db.source().await, room_id!("!r:x"), 10, 100)
		.await
		.expect("the query runs")
		.map_ok(|placement| placement.event_id.to_string())
		.try_collect()
		.await
		.expect("the rows read");

	assert_eq!(
		older,
		["$deoutliered", "$backfilled"],
		"a live event below the depth is appended, not prepended"
	);
}

#[tokio::test]
async fn relations_are_the_rooms_valid_relations() {
	let db = TempDb::new(
		"relations",
		"CREATE TABLE events (event_id TEXT, room_id TEXT);
		 CREATE TABLE event_relations (event_id TEXT, relates_to_id TEXT, relation_type TEXT);
		 INSERT INTO events VALUES ('$reply', '!r:x'), ('$edit', '!r:x'), ('$bad', '!r:x'),
		   ('$other', '!o:x');
		 INSERT INTO event_relations VALUES ('$reply', '$purged', 'm.thread'),
		   ('$edit', '$reply', 'm.replace'), ('$bad', 'no sigil', 'm.thread'),
		   ('$other', '$root', 'm.thread');",
	);

	let found = relations(&db.source().await, room_id!("!r:x"), None)
		.await
		.expect("the query runs");

	let mut found: Vec<_> = found
		.iter()
		.map(|related| {
			(
				related.child.as_str(),
				related.parent.as_str(),
				related.rel_type.to_string(),
				related.in_window,
			)
		})
		.collect();

	found.sort();

	assert_eq!(found, [
		("$edit", "$reply", "m.replace".to_owned(), true),
		("$reply", "$purged", "m.thread".to_owned(), true)
	]);
}

#[test]
fn only_a_target_appended_first_was_redacted_on_append() {
	let (normal, backfilled) = (PduCount::Normal, PduCount::Backfilled);
	assert!(redacted_on_append(normal(9), normal(5)));
	assert!(!redacted_on_append(normal(5), normal(9)), "the redaction came first");
	assert!(!redacted_on_append(normal(9), backfilled(-5)), "prepended after the redaction");
	assert!(
		!redacted_on_append(backfilled(-1), backfilled(-5)),
		"both prepended, newest first"
	);
}

#[test]
fn room_version_known() {
	assert_eq!(room_version(Some("10")).ok(), Some(RoomVersionId::V10));
}

#[test]
fn room_version_missing_is_an_error() { room_version(None).unwrap_err(); }

#[test]
fn room_version_unsupported_is_an_error() {
	room_version(Some("org.matrix.msc1767.10")).unwrap_err();
	room_version(Some("")).unwrap_err();
}

#[test]
fn soft_failed_reads_the_flag() {
	assert!(soft_failed(r#"{"soft_failed":true,"policy_server_spammy":true}"#));
	assert!(!soft_failed(r#"{"soft_failed":false}"#));
	assert!(!soft_failed("{}"));
}

#[test]
fn soft_failed_tolerates_malformed_metadata() {
	assert!(!soft_failed(r#"{"soft_failed":"yes"}"#));
	assert!(!soft_failed("not json"));
	assert!(!soft_failed("[]"));
}

#[test]
fn stripped_state_keeps_what_clients_see() {
	let json = serde_json::json!({"unsigned": {"invite_room_state": [
		{"type": "m.room.name", "state_key": "", "content": {"name": "Pending"}, "sender": "@r:x"},
		{"type": "m.room.create", "state_key": "", "content": {}, "sender": "@r:x", "room_id": "!r",
		 "auth_events": [], "signatures": {}},
		"not an event",
	]}});

	let state = stripped_state(&json, "invite_room_state");
	assert_eq!(state.len(), 2);
	assert_eq!(state[0]["content"]["name"], "Pending");
	assert!(state[1].get("signatures").is_none(), "{:?}", state[1]);
	assert!(stripped_state(&json, "knock_room_state").is_empty());
}

#[test]
fn imported_leaves_out_skipped_and_invalid_events() {
	let skipped = HashSet::from(["$skipped".to_owned()]);

	assert_eq!(imported("$kept", &skipped).map(EventId::as_str), Some("$kept"));
	assert!(imported("$skipped", &skipped).is_none());
	assert!(imported("not an event ID", &skipped).is_none());
}
