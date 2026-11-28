//! To-device messages still waiting for their device, such as room keys sent
//! while it was offline.

use std::{collections::HashSet, pin::pin};

use futures::TryStreamExt;
use ruma::{OwnedDeviceId, OwnedServerName, OwnedUserId};
use serde::Deserialize;
use serde_json::Value;
use tuwunel_core::{Result, err};
use tuwunel_service::Services;

use super::{
	Report,
	crypto::existing_device,
	source::{Dialect, Source},
};

#[derive(Deserialize, PartialEq, Debug)]
pub(super) struct Message {
	pub(super) sender: OwnedUserId,
	#[serde(rename = "type")]
	pub(super) event_type: String,
	pub(super) content: Value,
}

pub(super) const INBOX_SQL: &str =
	"SELECT user_id, device_id, message_json FROM device_inbox ORDER BY stream_id";

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	advance_counter_past_to_device_stream(services, source).await?;

	let mut rows = pin!(source.stream(INBOX_SQL, &[]).await?);

	let mut cleared: HashSet<(OwnedUserId, OwnedDeviceId)> = HashSet::new();
	while let Some(row) = rows.try_next().await? {
		let Some((user_id, device_id)) = existing_device(services, &row, report).await else {
			continue;
		};

		// Only this phase fills these queues; emptied first so a rerun doesn't deliver twice.
		if cleared.insert((user_id.clone(), device_id.clone())) {
			services
				.users
				.remove_to_device_events(&user_id, &device_id, None::<u64>)
				.await;
		}

		let message = serde_json::from_str::<Message>(row.get(2))
			.map_err(|e| err!("invalid to-device message: {e}"));
		let Some(message) = report.keep(format_args!("{user_id} {device_id}"), message) else {
			continue;
		};

		services.users.add_to_device_event(
			&message.sender,
			&user_id,
			&device_id,
			&message.event_type,
			&message.content,
		);

		Report::count(&mut report.to_device);
	}

	let unsent = source.count("device_federation_outbox").await?;
	if unsent > 0 {
		report.skip(format!(
			"{unsent} to-device messages for users on other servers were never sent"
		));
	}

	import_federation_inbox(services, source, report).await
}

/// The to-device message IDs Synapse took from each peer, so a peer retrying
/// one after the cutover isn't delivered it twice.
async fn import_federation_inbox(
	services: &Services,
	source: &Source,
	report: &mut Report,
) -> Result {
	let mut rows = pin!(
		source
			.stream("SELECT origin, message_id FROM device_federation_inbox", &[])
			.await?
	);

	while let Some(row) = rows.try_next().await? {
		let origin = OwnedServerName::try_from(row.get::<_, &str>(0))
			.map_err(|e| err!("invalid origin: {e}"));
		let Some(origin) = report.keep("device_federation_inbox", origin) else {
			continue;
		};

		services
			.transaction_ids
			.add_imported_to_device(&origin, row.get(1));

		Report::count(&mut report.to_device_seen);
	}

	Ok(())
}

/// A sliding sync client keeps the to-device `since` Synapse gave it, a
/// to-device stream position, across a lost `pos`, and tuwunel reads it as its
/// own count: it deletes the queue up to there and serves only what is newer.
/// Counted past every position Synapse issued, the imported queue is newer.
async fn advance_counter_past_to_device_stream(services: &Services, source: &Source) -> Result {
	let position = issued_to_device_position(source).await?;
	drop(
		services
			.globals
			.next_count_at_least(u64::try_from(position).unwrap_or(0)),
	);

	Ok(())
}

/// The highest to-device position Synapse handed out. The tables alone can sit
/// below what clients hold, since delivered messages are deleted;
/// `stream_positions` records it on either engine (SQLite has no sequence, and
/// synapse_port_db seeds PostgreSQL's from the tables).
async fn issued_to_device_position(source: &Source) -> Result<i64> {
	let issued = match source.dialect() {
		| Dialect::Postgres =>
			"(SELECT last_value FROM pg_sequences WHERE schemaname = current_schema() AND \
			 sequencename = 'device_inbox_sequence')",
		| Dialect::Sqlite => "NULL",
	};

	let row = source
		.rows(
			&format!(
				"SELECT max(position) FROM (SELECT {issued} AS position UNION ALL SELECT \
				 max(stream_id) FROM device_inbox UNION ALL SELECT max(stream_id) FROM \
				 device_federation_outbox UNION ALL SELECT max(stream_id) FROM stream_positions \
				 WHERE stream_name = 'to_device') p"
			),
			&[],
		)
		.await?;

	Ok(row
		.first()
		.and_then(|row| row.get::<_, Option<i64>>(0))
		.unwrap_or(0))
}

#[cfg(test)]
mod tests {
	use super::{super::source::TempDb, issued_to_device_position};

	#[tokio::test]
	async fn to_device_position_counts_what_clients_were_handed() {
		let db = TempDb::new(
			"todevice",
			"CREATE TABLE device_inbox (stream_id BIGINT);
			 CREATE TABLE device_federation_outbox (stream_id BIGINT);
			 CREATE TABLE stream_positions (stream_name TEXT, instance_name TEXT, stream_id BIGINT);
			 INSERT INTO device_inbox VALUES (1000006);
			 INSERT INTO stream_positions VALUES ('to_device', 'master', 1000015), ('events', 'master', \
			 9e9);",
		);

		let position = issued_to_device_position(&db.source().await)
			.await
			.expect("the query runs");

		assert_eq!(position, 1_000_015, "past the delivered and deleted messages");
	}
}
