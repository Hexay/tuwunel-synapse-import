use serde_json::Value;

use super::{
	appservice::{stream_position, unconfirmed},
	to_device, to_device_edu,
};
use crate::{Report, source::TempDb};

const SCHEMA: &str = "CREATE TABLE application_services_txns (as_id TEXT, txn_id BIGINT, event_ids \
                      TEXT);
	 CREATE TABLE device_federation_outbox (destination TEXT, stream_id BIGINT, messages_json \
                      TEXT);";

fn edu(buf: &[u8]) -> Value { serde_json::from_slice(buf).expect("an EDU") }

#[tokio::test]
async fn unconfirmed_transactions_in_order_each_whole() {
	let db = TempDb::new(
		"outbox-txns",
		&format!(
			"{SCHEMA}
			 INSERT INTO application_services_txns VALUES
			   ('bridge', 12, '[\"$c\", \"$d\"]'), ('bridge', 7, '[\"$a\", \"$b\"]'),
			   ('other', 9, '[\"$x\"]'), ('bridge', 13, 'not json');"
		),
	);
	let mut report = Report::default();

	let txns = unconfirmed(&db.source().await, "bridge", &mut report)
		.await
		.expect("the query runs");

	let txns: Vec<(i64, Vec<&str>)> = txns
		.iter()
		.map(|(txn, ids)| (*txn, ids.iter().map(|id| id.as_str()).collect()))
		.collect();
	assert_eq!(txns, [(7, vec!["$a", "$b"]), (12, vec!["$c", "$d"])]);
	assert_eq!(report.skipped.len(), 1, "{:?}", report.skipped);
	assert!(
		report.skipped[0].starts_with("appservice bridge txn 13"),
		"{:?}",
		report.skipped
	);
}

#[tokio::test]
async fn stream_position_only_where_synapse_kept_one() {
	let without = TempDb::new("outbox-nopos", SCHEMA);
	assert_eq!(
		stream_position(&without.source().await)
			.await
			.expect("runs"),
		None
	);

	let with = TempDb::new(
		"outbox-pos",
		"CREATE TABLE appservice_stream_position (lock CHAR, stream_ordering BIGINT);
		 INSERT INTO appservice_stream_position VALUES ('X', 1251);",
	);
	assert_eq!(
		stream_position(&with.source().await)
			.await
			.expect("runs"),
		Some(1251)
	);
}

#[tokio::test]
async fn to_device_grouped_by_server_in_stream_order() {
	let message = |id: &str| {
		format!(r#"{{"sender": "@a:hs", "type": "m.t", "message_id": "{id}", "messages": {{}}}}"#)
	};
	let db = TempDb::new(
		"outbox-todevice",
		&format!(
			"{SCHEMA}
			 INSERT INTO device_federation_outbox VALUES
			   ('b.test', 5, '{}'), ('a.test', 3, '{}'), ('b.test', 2, '{}'), ('bad name!', 4, '{}'),
			   ('a.test', 6, 'not json');",
			message("b5"),
			message("a3"),
			message("b2"),
			message("x4"),
		),
	);
	let mut report = Report::default();

	let edus = to_device(&db.source().await, &mut report)
		.await
		.expect("the query runs");

	let ids = |server: &str| -> Vec<String> {
		edus[server]
			.iter()
			.map(|buf| {
				edu(buf)["content"]["message_id"]
					.as_str()
					.unwrap()
					.to_owned()
			})
			.collect()
	};
	assert_eq!(edus.len(), 2);
	assert_eq!(ids("a.test"), ["a3"]);
	assert_eq!(ids("b.test"), ["b2", "b5"]);
	assert_eq!(report.to_device_outbound, 3);
	assert_eq!(report.skipped.len(), 2, "{:?}", report.skipped);
}

#[test]
fn to_device_edu_drops_tracing_context() {
	let stored = r#"{"sender": "@a:hs", "type": "m.room_key_request", "message_id": "m1",
		"messages": {"@b:other": {"DEV": {"k": 1}}}, "org.matrix.opentracing_context": "{}"}"#;

	let edu = edu(&to_device_edu(stored).expect("an EDU"));

	assert_eq!(edu["edu_type"], "m.direct_to_device");
	assert_eq!(edu["content"]["messages"]["@b:other"]["DEV"]["k"], 1);
	assert_eq!(edu["content"]["message_id"], "m1");
	assert!(
		edu["content"]
			.get("org.matrix.opentracing_context")
			.is_none()
	);
	to_device_edu("[]").unwrap_err();
	to_device_edu(r#"{"sender": "@a:hs"}"#).unwrap_err();
}
