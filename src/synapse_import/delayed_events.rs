//! Delayed events (MSC4140) Synapse hadn't sent yet, MatrixRTC leave events
//! above all. Each keeps its `delay_id`, by which its client restarts or
//! cancels it, and its due time, so one already overdue goes out when tuwunel
//! starts, as it would have when Synapse did.

use ruma::{
	MilliSecondsSinceUnixEpoch, OwnedEventId, ServerName, UInt, UserId, events::TimelineEventType,
};
use serde::Deserialize;
use tuwunel_core::{Result, err};
use tuwunel_service::{Services, delayed_events::Event};

use super::{
	Report,
	source::{Dialect, Row, Source},
};

#[derive(Deserialize)]
struct Redaction {
	redacts: Option<OwnedEventId>,
}

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	// Older Synapse releases lack the table, and later the sticky duration.
	if !source.has_table("delayed_events").await? {
		return Ok(());
	}

	let sticky = source
		.column_or("delayed_events", "sticky_duration_ms", "CAST(NULL AS BIGINT)")
		.await?;

	let content = content_as_text(source).await?;
	let rows = source
		.rows(
			&format!(
				"SELECT delay_id, user_localpart, delay, send_ts, room_id, event_type, \
				 state_key, origin_server_ts, {content}, {sticky} FROM delayed_events WHERE NOT \
				 is_processed ORDER BY send_ts, delay_id"
			),
			&[],
		)
		.await?;

	for row in rows {
		let delay_id: &str = row.get(0);
		let event = event(&row, services.globals.server_name());
		let Some(event) = report.keep(format_args!("delayed event {delay_id}"), event) else {
			continue;
		};

		if !services.users.is_active(&event.user_id).await {
			report.skip(format!("delayed event {delay_id}: {} is deactivated", event.user_id));
			continue;
		}

		services
			.delayed_events
			.schedule_with_id(delay_id, &event);

		Report::count(&mut report.delayed_events);
	}

	Ok(())
}

/// `content`, which Synapse stored as bytea until it became text (by 1.147).
async fn content_as_text(source: &Source) -> Result<&'static str> {
	if source.dialect() == Dialect::Sqlite {
		return Ok("CAST(content AS TEXT)");
	}

	let rows = source
		.rows(
			"SELECT data_type FROM information_schema.columns WHERE table_schema = \
			 current_schema() AND table_name = 'delayed_events' AND column_name = 'content'",
			&[],
		)
		.await?;

	Ok(match rows.first().map(|row| row.get::<_, &str>(0)) {
		| Some("bytea") => "convert_from(content, 'UTF8')",
		| _ => "content",
	})
}

fn event(row: &Row, server_name: &ServerName) -> Result<Event> {
	let event_type = TimelineEventType::from(row.get::<_, &str>(5));
	let content: &str = row.get(8);

	// The send route lifts a redaction's target out of its content too.
	let redacts = if event_type == TimelineEventType::RoomRedaction {
		serde_json::from_str::<Redaction>(content)?.redacts
	} else {
		None
	};

	let timestamp = row
		.get::<_, Option<i64>>(7)
		.map(|ts| UInt::try_from(ts).map(MilliSecondsSinceUnixEpoch))
		.transpose()?;

	Ok(Event {
		user_id: UserId::parse_with_server_name(row.get::<_, &str>(1), server_name)?,
		room_id: row
			.get::<_, &str>(4)
			.try_into()
			.map_err(|e| err!("invalid room ID: {e}"))?,
		event_type,
		state_key: row.get::<_, Option<&str>>(6).map(Into::into),
		content: serde_json::from_str(content)?,
		redacts,
		timestamp,
		delay_ms: u64::try_from(row.get::<_, i64>(2))?,
		due_ms: u64::try_from(row.get::<_, i64>(3))?,
		finalised: None,
		sticky_duration_ms: row
			.get::<_, Option<i64>>(9)
			.map(u64::try_from)
			.transpose()?,
	})
}
