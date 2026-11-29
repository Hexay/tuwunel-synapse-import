use super::{super::source::TempDb, Late, Scan, expiry_warning, reused, scan, signers, warnings};

const KEYS: &[(&str, u64)] = &[("ed25519:k1", 10), ("ed25519:k2", 20)];

fn event(id: &str, room: &str, ts: i64, keys: &[&str]) -> String {
	let signed: Vec<String> = keys
		.iter()
		.map(|k| format!("\"ed25519:{k}\":\"s\""))
		.collect();
	let json = format!(r#"{{"signatures":{{"a.test":{{{}}}}}}}"#, signed.join(","));
	format!(
		"INSERT INTO events VALUES ('{id}', '{room}', {ts}); INSERT INTO event_json VALUES \
		 ('{id}', '{json}');"
	)
}

fn late(expired_ts: u64, signed: usize, latest: i64) -> Late {
	Late { expired_ts, signed, latest }
}

#[tokio::test]
async fn one_scan_counts_each_key_after_its_own_expiry() {
	let events = [
		event("e1", "v5", 15, &["k1"]),
		event("e2", "v5", 15, &["k2"]),
		event("e3", "v5", 30, &["k2"]),
		event("e4", "v4", 30, &["k1"]),
		event("e5", "v5", 40, &["k1", "k2"]),
	];
	let db = TempDb::new(
		"oldkeys",
		&format!(
			"CREATE TABLE events (event_id TEXT, room_id TEXT, origin_server_ts BIGINT);
			 CREATE TABLE event_json (event_id TEXT, json TEXT);
			 CREATE TABLE rooms (room_id TEXT, room_version TEXT);
			 INSERT INTO rooms VALUES ('v5', '5'), ('v4', '4'); {}",
			events.concat()
		),
	);

	let scan = scan(&db.source().await, KEYS, "a.test")
		.await
		.expect("the scan runs");

	assert_eq!(scan["ed25519:k1"], late(10, 2, 40), "e1 and e5; e4's room is v4");
	assert_eq!(scan["ed25519:k2"], late(20, 2, 40), "e3 and e5; e2 is before k2's expiry");
	let warnings = warnings(&scan);
	assert!(warnings[0].starts_with("old_signing_keys ed25519:k1 has expired_ts 10, before 2"));
	assert!(warnings[1].starts_with("old_signing_keys ed25519:k2 has expired_ts 20, before 2"));
}

#[test]
fn a_delta_reuses_the_kept_scan_while_the_expiries_decide_it() {
	let kept: Scan = [
		("ed25519:k1".to_owned(), late(10, 2, 40)),
		("ed25519:k2".to_owned(), late(20, 0, i64::MIN)),
	]
	.into();

	let same = reused(&kept, KEYS).expect("unchanged expiries");
	assert_eq!(same.len(), 1, "{same:?}");
	assert!(same[0].contains("ed25519:k1 has expired_ts 10, before 2"), "{same:?}");

	let raised = reused(&kept, &[("ed25519:k1", 40), ("ed25519:k2", 25)]).expect("raised past");
	assert!(raised.is_empty(), "k1 raised to its latest event, k2 had none: {raised:?}");

	assert_eq!(reused(&kept, &[("ed25519:k1", 30)]), None, "raised, but not past 40");
	assert_eq!(reused(&kept, &[("ed25519:k2", 5)]), None, "lowered");
	assert_eq!(reused(&kept, &[("ed25519:k3", 5)]), None, "a key the shadow didn't scan");
}

#[test]
fn no_late_event_no_warning() {
	assert_eq!(expiry_warning("ed25519:a_old", 5, 0, i64::MIN), None);
}

#[test]
fn late_events_name_the_fix() {
	let warning = expiry_warning("ed25519:a_old", 5, 2, 9).expect("warning");
	assert!(warning.contains("expired_ts 5, before 2 event(s)"), "{warning}");
	assert!(warning.contains("Set its expired_ts to at least 9"), "{warning}");
	assert!(warning.contains("only a new import into an empty database"), "{warning}");
}

#[test]
fn only_our_signatures_count() {
	let event =
		r#"{"signatures":{"a.test":{"ed25519:k":"x"}},"content":{"body":"\"ed25519:o\""}}"#;
	assert_eq!(signers(event, "a.test"), ["ed25519:k"]);
	assert!(signers(event, "b.test").is_empty());
	assert!(signers("not json", "a.test").is_empty());
}
