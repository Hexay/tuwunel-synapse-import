//! The `/notifications` list: each push action of Synapse's that notified is
//! listed for its user at its event, with the same time, room, tag and
//! actions; tuwunel lists nothing else, but for its own admin room.
//!
//! Scoped to a delta's rooms (`Options::rooms`), only those rooms' lists are
//! read, on both sides: tuwunel's through the importer's by-room index
//! (`pusher::room_notification_counts`). Other rooms' lists aren't checked;
//! a full verify does.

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
		notifications::{Lookups, list_sql, notified, room_list_sql},
		source::Param,
	},
	Ctx, Verification,
};

const DOMAIN: &str = "notifications";

/// A user's list, by event count, as JSON (tuwunel's `Notified` has no `Eq`).
pub(super) type List = BTreeMap<u64, Value>;

type Lists = BTreeMap<OwnedUserId, List>;

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	info!("Verifying notifications");
	let services = ctx.services;
	let admin_room = admin_room(services).await;
	let scope = ctx.options.rooms.clone();
	let (mut expected, have) = match &scope {
		| None => {
			let expected = synapse_lists(ctx, list_sql(), None).await?;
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
			let mut expected = Lists::new();
			let mut have = Lists::new();
			for room_id in rooms {
				for (user_id, list) in synapse_lists(ctx, room_list_sql(), Some(room_id)).await? {
					expected.entry(user_id).or_default().extend(list);
				}

				listed_in_room(services, room_id, admin_room, &mut have).await;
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

/// Synapse's lists from `sql`, bound to `room_id` when given.
async fn synapse_lists(
	ctx: &mut Ctx<'_>,
	sql: &str,
	room_id: Option<&OwnedRoomId>,
) -> Result<Lists> {
	let services = ctx.services;
	let room = room_id.map(|room_id| room_id.as_str());
	let params: Vec<&dyn Param> = match &room {
		| Some(room) => vec![room],
		| None => Vec::new(),
	};

	let mut lists = Lists::new();
	let mut lookups = Lookups::default();
	let mut rows = pin!(ctx.source.stream(sql, &params).await?);
	while let Some(row) = rows.try_next().await? {
		match notified(services, &mut lookups, &row).await {
			| Ok((user_id, count, notified)) => {
				lists
					.entry(user_id)
					.or_default()
					.insert(count, serde_json::to_value(&notified)?);
			},
			| Err(e) => ctx.out.excuse(
				DOMAIN,
				format!("{} {}", row.get::<_, &str>(0), row.get::<_, &str>(1)),
				e,
			),
		}
	}

	Ok(lists)
}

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

/// What tuwunel lists in the room, by user. An index entry whose
/// notification is gone is skipped: only the list itself counts.
async fn listed_in_room(
	services: &Services,
	room_id: &OwnedRoomId,
	admin_room: Option<ShortRoomId>,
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
		let Ok(notified) = services
			.pusher
			.get_notification(&user_id, count)
			.await
		else {
			continue;
		};

		have.entry(user_id)
			.or_default()
			.insert(count, serde_json::to_value(&notified).unwrap_or_default());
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
