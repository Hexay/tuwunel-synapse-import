use std::collections::HashSet;

use ruma::{EventId, RoomVersionId};

use super::{
	events::{imported, soft_failed},
	out_of_band::stripped_state,
	room_version,
};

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
