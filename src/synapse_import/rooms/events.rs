//! A room's events as Synapse stored them, checked and converted to tuwunel's
//! stored form.
//!
//! Read in two passes, so no event is held in memory: every event is first
//! stored as an outlier, then the timeline is replayed from light rows, taking
//! each event back from tuwunel. Only the IDs of events that couldn't be
//! stored are kept.

use std::{collections::HashSet, pin::pin};

use futures::{Stream, TryStreamExt};
use ruma::{
	CanonicalJsonObject, CanonicalJsonValue, EventId, OwnedEventId, OwnedUserId, RoomId,
	RoomVersionId, canonical_json::redact_in_place, room_version_rules::RoomVersionRules,
};
use serde_json::Value;
use tuwunel_core::{Result, err};
use tuwunel_matrix::{Event as _, PduEvent, event::gen_event_id, room_version};
use tuwunel_service::Services;

use super::super::{
	Report,
	shadow::{Since, held},
	source::{Param, Source},
};

/// An event's place in the room's timeline.
pub(crate) struct Placement {
	pub(crate) event_id: OwnedEventId,

	/// Synapse's state group for the state after the event.
	pub(super) state_group: Option<i64>,

	/// Accepted but hidden, because it failed auth against the room's state.
	pub(crate) soft_failed: bool,

	/// Synapse's (topological, stream) ordering, which its pagination tokens
	/// name.
	pub(super) synapse_position: (i64, i64),
}

/// Stores every accepted event of the room as an outlier. Auth chains stay
/// that way; the timeline's events are appended from them later. Events
/// Synapse rejected are left out and counted: tuwunel treats every stored
/// outlier as auth-checked, serving it and authorising with it. Events tuwunel
/// can't store are reported, and their IDs returned with the rejected ones.
pub(super) async fn store_outliers(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	version: &RoomVersionId,
	since: Option<Since>,
	erased: &HashSet<OwnedUserId>,
	report: &mut Report,
) -> Result<HashSet<String>> {
	let positions = since.map(|since| since.params());
	let rows = Rows {
		condition: &Since::condition_of(since, 1),
		positions: positions
			.as_ref()
			.map_or(&[], |positions| positions.as_slice()),
	};

	let mut skipped = HashSet::new();
	store_outliers_where(services, source, room_id, version, rows, erased, &mut skipped, report)
		.await?;

	Ok(skipped)
}

/// A room's rows past `e.room_id = $1`: an `AND ...` on `events e`, binding
/// `positions` from `$2` on; a delta's rows are passed over where held.
pub(super) struct Rows<'a> {
	pub(super) condition: &'a str,
	pub(super) positions: &'a [i64],
}

/// As [`store_outliers`], adding to `skipped`; a row already in it was left
/// out and counted by an earlier pass over the room, and is passed over.
#[expect(clippy::too_many_arguments)]
pub(super) async fn store_outliers_where(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	version: &RoomVersionId,
	rows: Rows<'_>,
	erased: &HashSet<OwnedUserId>,
	skipped: &mut HashSet<String>,
	report: &mut Report,
) -> Result {
	let rules = room_version::rules(version)?;
	let sql = format!(
		"SELECT e.event_id, j.json, e.outlier, e.rejection_reason IS NOT NULL OR r.event_id IS \
		 NOT NULL FROM events e JOIN event_json j USING (event_id) LEFT JOIN rejections r USING \
		 (event_id) WHERE e.room_id = $1 {}",
		rows.condition
	);
	let delta = !rows.positions.is_empty();
	let mut rows = pin!(
		source
			.stream(&sql, &room_params(&room_id.as_str(), rows.positions))
			.await?
	);

	while let Some(row) = rows.try_next().await? {
		let event_id: &str = row.get(0);
		if skipped.contains(event_id) || (delta && held(services, event_id, row.get(2)).await) {
			continue;
		}

		if row.get::<_, bool>(3) {
			Report::count(&mut report.rejected);
			skipped.insert(event_id.to_owned());
			continue;
		}

		match convert(room_id, event_id, row.get(1), version, &rules, erased) {
			| Ok((pdu, json)) => {
				services
					.timeline
					.add_pdu_outlier(pdu.event_id(), &json);

				if row.get::<_, bool>(2) {
					Report::count(&mut report.outliers);
				}
			},
			| Err(e) => {
				report.skip(format!("{room_id} event {event_id}: {e}"));
				skipped.insert(event_id.to_owned());
			},
		}
	}

	Ok(())
}

/// `event_id` if it was stored, for a row that refers to it.
pub(super) fn imported<'a>(event_id: &'a str, skipped: &HashSet<String>) -> Option<&'a EventId> {
	if skipped.contains(event_id) {
		return None;
	}

	event_id.try_into().ok()
}

/// The room's timeline in the order Synapse's /messages pages it: by depth,
/// then stream order. Stream order alone is wrong for backfilled events: each
/// batch is numbered -1, -2, ... oldest first, which reverses it, and a gap
/// filled by backfill sits mid-timeline, not before it. An invalid event ID
/// was already reported by `store_outliers`, and is passed over.
pub(crate) async fn timeline(
	source: &Source,
	room_id: &RoomId,
	since: Option<Since>,
) -> Result<impl Stream<Item = Result<Placement>> + Send + use<>> {
	let positions = since.map(|since| since.params());
	let rows = Rows {
		condition: &Since::condition_of(since, 1),
		positions: positions
			.as_ref()
			.map_or(&[], |positions| positions.as_slice()),
	};

	placements(source, room_id, rows, "e.topological_ordering, e.stream_ordering").await
}

/// The room's timeline events below `depth` at stream positions up to
/// `before_shadow`, newest first: Synapse's backfill, numbered below every
/// position, and outliers it held before the shadow and backfill made timeline
/// events, which keep theirs. Synapse's sync never delivers either. An event
/// persisted live since, from a fork below `depth` too, is appended.
pub(crate) async fn older_than(
	source: &Source,
	room_id: &RoomId,
	depth: i64,
	before_shadow: i64,
) -> Result<impl Stream<Item = Result<Placement>> + Send + use<>> {
	let positions = [depth, before_shadow];
	let rows = Rows {
		condition: "AND e.topological_ordering < $2 AND e.stream_ordering <= $3",
		positions: &positions,
	};

	placements(source, room_id, rows, "e.topological_ordering DESC, e.stream_ordering DESC").await
}

/// The room's timeline events at or above `depth`, inside the history tuwunel
/// holds, that Synapse backfilled: numbered below `below`, or outliers it held
/// at positions up to `before_shadow` that backfill made timeline events;
/// newest first.
pub(super) async fn backfilled_within(
	source: &Source,
	room_id: &RoomId,
	below: i64,
	before_shadow: i64,
	depth: i64,
) -> Result<impl Stream<Item = Result<Placement>> + Send + use<>> {
	let positions = [below, before_shadow, depth];
	let rows = Rows {
		condition: "AND e.topological_ordering >= $4 AND (e.stream_ordering < $2 OR \
		            (e.stream_ordering <= $3 AND e.event_id IN (SELECT event_id FROM \
		            ex_outlier_stream)))",
		positions: &positions,
	};

	placements(source, room_id, rows, "e.topological_ordering DESC, e.stream_ordering DESC").await
}

async fn placements(
	source: &Source,
	room_id: &RoomId,
	rows: Rows<'_>,
	order: &str,
) -> Result<impl Stream<Item = Result<Placement>> + Send + use<>> {
	let sql = format!(
		"SELECT e.event_id, j.internal_metadata, g.state_group, e.topological_ordering, \
		 e.stream_ordering FROM events e JOIN event_json j USING (event_id) LEFT JOIN \
		 event_to_state_groups g USING (event_id) LEFT JOIN rejections r USING (event_id) WHERE \
		 e.room_id = $1 AND NOT e.outlier AND e.rejection_reason IS NULL AND r.event_id IS NULL \
		 {} ORDER BY {order}",
		rows.condition
	);
	let rows = source
		.stream(&sql, &room_params(&room_id.as_str(), rows.positions))
		.await?;

	Ok(rows.try_filter_map(async |row| {
		Ok(OwnedEventId::try_from(row.get::<_, &str>(0))
			.ok()
			.map(|event_id| Placement {
				event_id,
				state_group: row.get(2),
				soft_failed: soft_failed(row.get(1)),
				synapse_position: (row.get(3), row.get(4)),
			}))
	}))
}

/// The room, then the rows' positions.
pub(super) fn room_params<'a>(room_id: &'a &'a str, positions: &'a [i64]) -> Vec<&'a dyn Param> {
	let mut params: Vec<&dyn Param> = vec![room_id];
	for position in positions {
		params.push(position);
	}

	params
}

pub(crate) fn convert(
	room_id: &RoomId,
	event_id: &str,
	json: &str,
	version: &RoomVersionId,
	rules: &RoomVersionRules,
	erased: &HashSet<OwnedUserId>,
) -> Result<(PduEvent, CanonicalJsonObject)> {
	// Old room versions allow floats and integers beyond 2^53, which canonical JSON refuses.
	let mut json: CanonicalJsonObject = serde_json::from_str(json)
		.map_err(|e| err!("not canonical JSON, which tuwunel can't store: {e}"))?;

	// Not covered by hashes or signatures; tuwunel rebuilds it.
	json.remove("unsigned");

	let event_id: OwnedEventId = event_id
		.try_into()
		.map_err(|e| err!("invalid event ID: {e}"))?;

	if gen_event_id(&json, version)? != event_id {
		return Err(err!("its reference hash doesn't match its event ID"));
	}

	// Synapse prunes an erased user's events whenever it serves them.
	let sender = json
		.get("sender")
		.and_then(CanonicalJsonValue::as_str)
		.and_then(|sender| OwnedUserId::try_from(sender).ok());

	if sender.is_some_and(|sender| erased.contains(&sender)) {
		redact_in_place(&mut json, &rules.redaction, None)
			.map_err(|e| err!("cannot prune an erased user's event: {e}"))?;
	}

	PduEvent::from_object_federation(room_id, &event_id, json, rules)
}

/// Synapse also marks an event a policy server called spam soft-failed.
pub(crate) fn soft_failed(internal_metadata: &str) -> bool {
	serde_json::from_str::<Value>(internal_metadata)
		.ok()
		.and_then(|metadata| metadata.get("soft_failed")?.as_bool())
		.unwrap_or(false)
}
