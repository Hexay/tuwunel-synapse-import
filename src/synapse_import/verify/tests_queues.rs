//! The pusher, threepid, to-device, notification and registration token
//! comparisons: each passes on equal sides and names the difference otherwise.

use std::{
	collections::BTreeMap,
	time::{Duration, UNIX_EPOCH},
};

use ruma::{
	MilliSecondsSinceUnixEpoch, OwnedDeviceId, OwnedUserId, UInt, api::client::push::Pusher,
};
use serde_json::{Value, json};
use tuwunel_service::registration_tokens::{DatabaseTokenInfo, TokenExpires};

use super::{
	super::inbox::Message, inbox, notifications, pushers, registration, report::Verification,
	threepids,
};

fn user() -> OwnedUserId { "@a:x".try_into().expect("a user ID") }

fn kinds(out: &Verification) -> Vec<(&str, &str)> {
	out.mismatches
		.iter()
		.map(|m| (m.domain, m.kind))
		.collect()
}

fn at(millis: u32) -> MilliSecondsSinceUnixEpoch {
	MilliSecondsSinceUnixEpoch(UInt::from(millis))
}

#[test]
fn threepids_match_or_name_the_missing_changed_and_extra_address() {
	let want =
		BTreeMap::from([("a@x".to_owned(), (at(1), at(2))), ("b@x".to_owned(), (at(3), at(4)))]);
	let mut out = Verification::new(0, "seed");
	threepids::compare(&mut out, &user(), &want, &want);
	assert!(out.passed(), "the same bindings pass");

	let have =
		BTreeMap::from([("a@x".to_owned(), (at(1), at(9))), ("c@x".to_owned(), (at(0), at(0)))]);
	let mut out = Verification::new(0, "seed");
	threepids::compare(&mut out, &user(), &want, &have);
	assert_eq!(kinds(&out), [
		("threepids", "differs"),
		("threepids", "missing"),
		("threepids", "extra")
	]);
}

fn message(body: u32) -> Message {
	Message {
		sender: user(),
		event_type: "m.room_key".to_owned(),
		content: json!({ "n": body }),
	}
}

#[test]
fn to_device_queues_match_in_order_or_name_where_they_part() {
	let device = (user(), OwnedDeviceId::from("D"));
	let want = [message(1), message(2)];
	let mut out = Verification::new(0, "seed");
	inbox::compare(&mut out, &device, &want, &[message(1), message(2)]);
	assert!(out.passed(), "the same queue passes");
	assert_eq!(out.domains["to_device"].matched, 2, "each message matched");

	let mut out = Verification::new(0, "seed");
	inbox::compare(&mut out, &device, &want, &[message(2), message(1)]);
	assert_eq!(kinds(&out), [("to_device", "differs")], "reordered");

	let mut out = Verification::new(0, "seed");
	inbox::compare(&mut out, &device, &want, &[message(1)]);
	assert_eq!(kinds(&out), [("to_device", "missing")], "one lost");

	let mut out = Verification::new(0, "seed");
	inbox::compare(&mut out, &device, &[], &[message(1)]);
	assert_eq!(kinds(&out), [("to_device", "extra")], "one Synapse never queued");
}

#[test]
fn notification_lists_match_by_count_or_name_the_field() {
	let entry = |ts: u64| json!({ "ts": ts, "sroomid": 7, "actions": ["notify"] });
	let want = BTreeMap::from([(10, entry(1)), (11, entry(2))]);
	let mut out = Verification::new(0, "seed");
	notifications::compare(&mut out, &user(), &want, &want);
	assert!(out.passed(), "the same list passes");

	let have = BTreeMap::from([(10, entry(5)), (12, entry(2))]);
	let mut out = Verification::new(0, "seed");
	notifications::compare(&mut out, &user(), &want, &have);
	assert_eq!(kinds(&out), [
		("notifications", "differs"),
		("notifications", "missing"),
		("notifications", "extra")
	]);
	assert_eq!(out.mismatches[0].detail, "ts", "the differing field is named");
}

#[test]
fn registration_tokens_compare_uses_and_both_limits() {
	let limits = |max_uses, secs: Option<u64>| TokenExpires {
		max_uses,
		max_age: secs.map(|secs| UNIX_EPOCH + Duration::from_secs(secs)),
	};
	let have = DatabaseTokenInfo {
		uses: 1,
		expires: limits(Some(3), Some(9)),
	};
	assert_eq!(registration::differs((1, limits(Some(3), Some(9))), &have), None);
	assert!(
		registration::differs((2, limits(Some(3), Some(9))), &have)
			.is_some_and(|d| d.starts_with("uses"))
	);
	assert!(
		registration::differs((1, limits(None, Some(9))), &have)
			.is_some_and(|d| d.starts_with("max uses"))
	);
	assert!(
		registration::differs((1, limits(Some(3), None)), &have)
			.is_some_and(|d| d.starts_with("expiry"))
	);
}

fn pusher(value: Value) -> Pusher { serde_json::from_value(value).expect("a pusher") }

#[test]
fn pushers_compare_every_field() {
	let base = json!({
		"pushkey": "k", "kind": "http", "app_id": "org.x", "app_display_name": "X",
		"device_display_name": "D", "lang": "en",
		"data": { "url": "https://push.x/_matrix/push/v1/notify", "format": "event_id_only" },
	});
	let want = pusher(base.clone());
	assert_eq!(pushers::differing(Some(&want), &want), None, "the same pusher matches");

	let mut changed = base;
	changed["lang"] = json!("de");
	changed["data"]["url"] = json!("https://elsewhere.x/_matrix/push/v1/notify");
	let detail = pushers::differing(Some(&want), &pusher(changed));
	assert_eq!(detail.as_deref(), Some("data, lang"), "both changed fields named");
}
