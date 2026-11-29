//! Unread counts and the `/notifications` list. After receipts, which the
//! counts were taken against, and before anything live can append.
//!
//! Synapse keeps a user's unread notifications as rolled-up summaries plus the
//! push actions since the last roll-up, and recomputes the counts from both on
//! every sync; [`counts`] repeats that computation once and stores the result
//! in tuwunel's counters. [`stamps`] records each receipt as the point the room
//! or thread was read to, which decides `/notifications`' `read` flag. The
//! list itself is Synapse's push actions that notified, which it keeps for a
//! day (highlights for a month), so tuwunel lists what Synapse would have.

mod counts;
mod list;
mod stamps;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use ruma::{OwnedEventId, OwnedUserId, api::client::push::ProfileTag, push::Actions};
use tuwunel_core::{Err, Result, err};
use tuwunel_matrix::{PduCount, PduId};
use tuwunel_service::{Services, pusher::Notified, rooms::short::ShortRoomId};

use super::{
	Report,
	source::{Source, user_id},
};
use crate::source::Row;

/// What Synapse stores as the empty string: its usual actions, by whether
/// they highlight.
const DEFAULT_NOTIFY: &str = r#"["notify",{"set_tweak":"highlight","value":false}]"#;
const DEFAULT_HIGHLIGHT: &str =
	r#"["notify",{"set_tweak":"sound","value":"default"},{"set_tweak":"highlight"}]"#;

/// A delta brings the list up to date (list.rs): Synapse deletes push actions
/// the shadow had listed.
pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	counts::import(services, source, report).await?;
	stamps::import(services, source).await?;
	list::list(services, source, report).await
}

/// The push actions that notified, of every local user.
pub(super) fn list_sql() -> &'static str {
	"SELECT a.user_id, a.event_id, a.actions, a.highlight, a.profile_tag, e.received_ts FROM \
	 event_push_actions a JOIN events e USING (event_id) WHERE a.notif = 1 AND a.user_id IN \
	 (SELECT name FROM users) ORDER BY a.stream_ordering"
}

/// `list_sql`'s rows in the room `$1` past the position `$2`.
pub(super) fn room_list_sql() -> &'static str {
	"SELECT a.user_id, a.event_id, a.actions, a.highlight, a.profile_tag, e.received_ts FROM \
	 event_push_actions a JOIN events e USING (event_id) WHERE a.notif = 1 AND a.room_id = $1 \
	 AND a.stream_ordering > $2 AND a.user_id IN (SELECT name FROM users) ORDER BY \
	 a.stream_ordering"
}

/// The user and event of `list_sql`'s rows in the room `$1` up to the
/// position `$2`.
pub(super) fn room_keys_sql() -> &'static str {
	"SELECT a.user_id, a.event_id FROM event_push_actions a JOIN events e USING (event_id) WHERE \
	 a.notif = 1 AND a.room_id = $1 AND a.stream_ordering <= $2 AND a.user_id IN (SELECT name \
	 FROM users) ORDER BY a.stream_ordering"
}

/// Rows come an event at a time, one per notified member, mostly with the
/// same few action lists, so both lookups are cached.
#[derive(Default)]
pub(super) struct Lookups {
	event: Option<(String, Result<Place, String>)>,
	actions: HashMap<(String, bool), Actions>,
}

/// An event's room and its count in that room's timeline.
type Place = (ShortRoomId, u64);

impl Lookups {
	async fn place(&mut self, services: &Services, event_id: &str) -> Result<Place> {
		if self
			.event
			.as_ref()
			.is_none_or(|(cached, _)| cached != event_id)
		{
			let place = place(services, event_id).await;
			self.event = Some((event_id.to_owned(), place.map_err(|e| e.to_string())));
		}

		match &self.event {
			| Some((_, Ok(place))) => Ok(*place),
			| Some((_, Err(e))) => Err!("{e}"),
			| None => unreachable!("cached above"),
		}
	}

	fn actions(&mut self, stored: &str, highlight: bool) -> Result<Actions> {
		let key = (stored.to_owned(), highlight);
		if let Some(actions) = self.actions.get(&key) {
			return Ok(actions.clone());
		}

		let parsed = actions(stored, highlight)?;
		self.actions.insert(key, parsed.clone());
		Ok(parsed)
	}
}

async fn place(services: &Services, event_id: &str) -> Result<Place> {
	let event_id = OwnedEventId::try_from(event_id).map_err(|e| err!("{e}"))?;
	let pdu_id: PduId = services
		.timeline
		.get_pdu_id(&event_id)
		.await
		.map_err(|_| err!("the event wasn't imported"))?
		.into();

	let PduCount::Normal(count) = pdu_id.count else {
		return Err!("the event is backfilled");
	};

	Ok((pdu_id.shortroomid, count))
}

/// A list row as tuwunel stores it: the user, the event's count, and what
/// notified.
pub(super) async fn notified(
	services: &Services,
	lookups: &mut Lookups,
	row: &Row,
) -> Result<(OwnedUserId, u64, Notified)> {
	let user_id = user_id(row, 0)?;
	let (sroomid, count) = lookups.place(services, row.get(1)).await?;
	let actions = lookups.actions(row.get(2), row.get::<_, i16>(3) == 1)?;
	let ts = row
		.get::<_, Option<i64>>(5)
		.and_then(|ts| u64::try_from(ts).ok())
		.ok_or_else(|| err!("Synapse has no time it received the event"))?;

	let notified = Notified {
		ts,
		sroomid,
		tag: row
			.get::<_, Option<&str>>(4)
			.map(ProfileTag::from),
		actions,
	};

	Ok((user_id, count, notified))
}

/// Where `notified` lists a `room_keys_sql` row: its user and the event's
/// count.
pub(super) async fn listed_at(
	services: &Services,
	lookups: &mut Lookups,
	row: &Row,
) -> Result<(OwnedUserId, u64)> {
	let user_id = user_id(row, 0)?;
	let (_, count) = lookups.place(services, row.get(1)).await?;

	Ok((user_id, count))
}

/// A push action's actions as Synapse stored them, compressed or not.
fn actions(stored: &str, highlight: bool) -> Result<Actions> {
	let json = match stored {
		| "" if highlight => DEFAULT_HIGHLIGHT,
		| "" => DEFAULT_NOTIFY,
		| json => json,
	};

	serde_json::from_str(json).map_err(|e| err!("Synapse stored invalid actions: {e}"))
}
