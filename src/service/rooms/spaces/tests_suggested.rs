use ruma::{
	UInt,
	api::federation::space::SpaceHierarchyParentSummary,
	owned_room_id,
	room::{JoinRuleSummary, RoomSummary},
};
use serde_json::json;

use super::retain_suggested;

fn space() -> SpaceHierarchyParentSummary {
	let child = |room: &str, suggested: bool| {
		serde_json::from_value(json!({
			"content": { "via": ["example.org"], "suggested": suggested },
			"origin_server_ts": 1,
			"sender": "@alice:example.org",
			"state_key": room,
			"type": "m.space.child",
		}))
		.unwrap()
	};

	SpaceHierarchyParentSummary {
		summary: RoomSummary::new(
			owned_room_id!("!space:example.org"),
			JoinRuleSummary::Public,
			true,
			UInt::from(1_u32),
			true,
		),
		children_state: vec![child("!a:example.org", false), child("!b:example.org", true)],
	}
}

fn children(summary: &SpaceHierarchyParentSummary) -> Vec<String> {
	summary
		.children_state
		.iter()
		.map(|child| {
			child
				.get_field::<String>("state_key")
				.unwrap()
				.unwrap()
		})
		.collect()
}

#[test]
fn suggested_only_keeps_only_suggested_children_state() {
	assert_eq!(children(&retain_suggested(space(), true)), ["!b:example.org"]);
}

#[test]
fn without_suggested_only_every_child_stays() {
	assert_eq!(children(&retain_suggested(space(), false)), [
		"!a:example.org",
		"!b:example.org"
	]);
}
