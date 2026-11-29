//! The `/notifications` list: each push action of Synapse's that notified is
//! listed for its user at its event, with the same time, room, tag and
//! actions; tuwunel lists nothing else, but for its own admin room.
//!
//! Scoped to a delta's rooms (`Options::rooms`), only those rooms' lists are
//! read, on both sides: tuwunel's through the importer's by-room index
//! (`pusher::room_notification_counts`). Of the push actions from before the
//! shadow import only who is listed where is compared, not what: Synapse
//! never changes one, only deletes it, and the delta lists them as the
//! shadow did. Other rooms' lists aren't checked; a full verify does.

use std::{
	collections::{BTreeMap, BTreeSet},
	pin::pin,
};

use futures::{StreamExt, TryStreamExt};
use ruma::{OwnedRoomId, OwnedUserId};
use serde_json::Value;
use tuwunel_core::{Result, info};
use tuwunel_service::{Services, rooms::short::ShortRoomId};

use super::{
	super::{
		notifications::{Lookups, list_sql, listed_at, notified, room_keys_sql, room_list_sql},
		shadow,
		source::{Param, Row},
	},
	Ctx, Verification,
};

const DOMAIN: &str = "notifications";

/// A user's list, by event count, as JSON (tuwunel's `Notified` has no `Eq`).
/// `Null` stands for an entry compared by its place alone.
pub(super) type List = BTreeMap<u64, Value>;

type Lists = BTreeMap<OwnedUserId, List>;

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	info!("Verifying notifications");
	let services = ctx.services;
	let admin_room = admin_room(services).await;
	let scope = ctx.options.rooms.clone();
	let (mut expected, have) = match &scope {
		| None => {
			let expected = synapse_lists(ctx, list_sql(), &[]).await?;
			let users: BTreeSet<OwnedUserId> = expected
				.keys()
				.chain(ctx.active.iter())
				.cloned()
				.collect();

			let mut have = Lists::new();
			for user_id in users {
				let listed = listed(services, &user_id, admin_room).await;
				have.insert(user_id, listed);
			}

			(expected, have)
		},
		| Some(rooms) => {
			let since = shadow::events_max(services).unwrap_or(i64::MIN);
			let mut expected = Lists::new();
			let mut have = Lists::new();
			for room_id in rooms {
				let room = room_id.as_str();
				let params: [&dyn Param; 2] = [&room, &since];
				let mut lists = synapse_places(ctx, &params).await?;
				for (user_id, list) in synapse_lists(ctx, room_list_sql(), &params).await? {
					lists.entry(user_id).or_default().extend(list);
				}

				listed_in_room(services, room_id, admin_room, &lists, &mut have).await;
				for (user_id, list) in lists {
					expected.entry(user_id).or_default().extend(list);
				}
			}

			(expected, have)
		},
	};

	info!("Verifying notifications: both lists read");
	let users: BTreeSet<OwnedUserId> = expected
		.keys()
		.chain(have.keys())
		.cloned()
		.collect();

	let none = List::new();
	for user_id in users {
		let want = expected.remove(&user_id).unwrap_or_default();
		compare(&mut ctx.out, &user_id, &want, have.get(&user_id).unwrap_or(&none));
	}

	Ok(())
}

/// Synapse's lists from `sql`.
async fn synapse_lists(ctx: &mut Ctx<'_>, sql: &str, params: &[&dyn Param]) -> Result<Lists> {
	let services = ctx.services;
	let mut lists = Lists::new();
	let mut lookups = Lookups::default();
	let mut rows = pin!(ctx.source.stream(sql, params).await?);
	while let Some(row) = rows.try_next().await? {
		match notified(services, &mut lookups, &row).await {
			| Ok((user_id, count, notified)) => {
				lists
					.entry(user_id)
					.or_default()
					.insert(count, serde_json::to_value(&notified)?);
			},
			| Err(e) => ctx.out.excuse(DOMAIN, subject(&row), e),
		}
	}

	Ok(lists)
}

/// Where Synapse's push actions in the room up to the shadow's position are
/// listed, as `Null` entries (`room_keys_sql`).
async fn synapse_places(ctx: &mut Ctx<'_>, params: &[&dyn Param]) -> Result<Lists> {
	let services = ctx.services;
	let mut lists = Lists::new();
	let mut lookups = Lookups::default();
	let mut rows = pin!(ctx.source.stream(room_keys_sql(), params).await?);
	while let Some(row) = rows.try_next().await? {
		match listed_at(services, &mut lookups, &row).await {
			| Ok((user_id, count)) => {
				lists
					.entry(user_id)
					.or_default()
					.insert(count, Value::Null);
			},
			| Err(e) => ctx.out.excuse(DOMAIN, subject(&row), e),
		}
	}

	Ok(lists)
}

fn subject(row: &Row) -> String { format!("{} {}", row.get::<_, &str>(0), row.get::<_, &str>(1)) }

async fn admin_room(services: &Services) -> Option<ShortRoomId> {
	let room_id = services.admin.get_admin_room().await.ok()?;
	services
		.short
		.get_shortroomid(&room_id)
		.await
		.ok()
}

async fn listed(
	services: &Services,
	user_id: &OwnedUserId,
	admin_room: Option<ShortRoomId>,
) -> List {
	services
		.pusher
		.get_notifications(user_id, None)
		.filter(|(_, notified)| std::future::ready(Some(notified.sroomid) != admin_room))
		.map(|(count, notified)| (count, serde_json::to_value(&notified).unwrap_or_default()))
		.collect()
		.await
}

/// What tuwunel lists in the room, by user, read as far as `expected` is:
/// an entry Synapse's list has as `Null` is taken from the index alone. Any
/// other is read, and skipped when its notification is gone.
async fn listed_in_room(
	services: &Services,
	room_id: &OwnedRoomId,
	admin_room: Option<ShortRoomId>,
	expected: &Lists,
	have: &mut Lists,
) {
	let Ok(sroomid) = services.short.get_shortroomid(room_id).await else {
		return;
	};

	if Some(sroomid) == admin_room {
		return;
	}

	let counts: Vec<(OwnedUserId, u64)> = services
		.pusher
		.room_notification_counts(sroomid)
		.collect()
		.await;

	for (user_id, count) in counts {
		let placed_only = expected
			.get(&user_id)
			.and_then(|list| list.get(&count))
			.is_some_and(Value::is_null);

		let value = if placed_only {
			Value::Null
		} else {
			let Ok(notified) = services
				.pusher
				.get_notification(&user_id, count)
				.await
			else {
				continue;
			};

			serde_json::to_value(&notified).unwrap_or_default()
		};

		have.entry(user_id)
			.or_default()
			.insert(count, value);
	}
}

pub(super) fn compare(out: &mut Verification, user_id: &OwnedUserId, want: &List, have: &List) {
	let subject = |count: &u64| format!("{user_id} at {count}");
	for (count, notified) in want {
		match have.get(count) {
			| Some(have) if have == notified => out.matched(DOMAIN),
			| Some(have) => out.differs(DOMAIN, subject(count), fields(notified, have)),
			| None => out.missing(DOMAIN, subject(count), "not listed"),
		}
	}

	for count in have
		.keys()
		.filter(|count| !want.contains_key(*count))
	{
		out.extra(DOMAIN, subject(count), "not in Synapse's list");
	}
}

fn fields(want: &Value, have: &Value) -> String {
	let keys = |value: &Value| {
		value
			.as_object()
			.map(|object| object.keys().cloned().collect::<BTreeSet<_>>())
			.unwrap_or_default()
	};

	keys(want)
		.union(&keys(have))
		.filter(|key| want.get(*key) != have.get(*key))
		.cloned()
		.collect::<Vec<_>>()
		.join(", ")
}
