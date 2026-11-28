//! The `/notifications` list: each push action of Synapse's that notified is
//! listed for its user at its event, with the same time, room, tag and
//! actions; tuwunel lists nothing else, but for its own admin room.
//!
//! Scoped to a delta's rooms (`Options::rooms`), only their notifications are
//! compared whole. A delta brings every room's list up to date, so the rest
//! are still checked to be listed at the same events, and nothing else listed,
//! but their contents aren't read: on a large server that's most of the time.

use std::{
	collections::{BTreeMap, BTreeSet, HashSet},
	pin::pin,
};

use futures::{StreamExt, TryStreamExt};
use ruma::OwnedUserId;
use serde_json::Value;
use tuwunel_core::{Result, info};
use tuwunel_service::{Services, rooms::short::ShortRoomId};

use super::{
	super::notifications::{Lookups, list_sql, notified},
	Ctx, Verification,
};

const DOMAIN: &str = "notifications";

/// A user's list, by event count, as JSON (tuwunel's `Notified` has no `Eq`).
pub(super) type List = BTreeMap<u64, Value>;

/// Synapse's list for one user: compared whole, or (outside a scope) by count.
#[derive(Default)]
struct Want {
	whole: List,
	counted: HashSet<u64>,
}

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	info!("Verifying notifications");
	let services = ctx.services;
	let scope = scope(ctx).await;
	let mut expected: BTreeMap<OwnedUserId, Want> = BTreeMap::new();
	let mut lookups = Lookups::default();
	let mut rows = pin!(ctx.source.stream(list_sql(), &[]).await?);
	while let Some(row) = rows.try_next().await? {
		match notified(services, &mut lookups, &row).await {
			| Ok((user_id, count, notified)) => {
				let want = expected.entry(user_id).or_default();
				if scope
					.as_ref()
					.is_none_or(|scope| scope.contains(&notified.sroomid))
				{
					want.whole
						.insert(count, serde_json::to_value(&notified)?);
				} else {
					want.counted.insert(count);
				}
			},
			| Err(e) => ctx.out.excuse(
				DOMAIN,
				format!("{} {}", row.get::<_, &str>(0), row.get::<_, &str>(1)),
				e,
			),
		}
	}

	info!("Verifying notifications: Synapse's list read");
	let users: BTreeSet<OwnedUserId> = expected
		.keys()
		.chain(ctx.active.iter())
		.cloned()
		.collect();

	let admin_room = match services.admin.get_admin_room().await {
		| Ok(room_id) => services
			.short
			.get_shortroomid(&room_id)
			.await
			.ok(),
		| Err(_) => None,
	};

	for user_id in users {
		let mut want = expected.remove(&user_id).unwrap_or_default();
		let have = match scope {
			| None => listed(services, &user_id, admin_room).await,
			| Some(_) =>
				listed_scoped(&mut ctx.out, services, &user_id, &mut want, admin_room).await,
		};

		compare(&mut ctx.out, &user_id, &want.whole, &have);
	}

	Ok(())
}

/// The scoped rooms' short ids; `None` when every room is checked.
async fn scope(ctx: &Ctx<'_>) -> Option<HashSet<ShortRoomId>> {
	let rooms = ctx.options.rooms.as_ref()?;
	let mut short = HashSet::with_capacity(rooms.len());
	for room_id in rooms {
		if let Ok(id) = ctx.services.short.get_shortroomid(room_id).await {
			short.insert(id);
		}
	}

	Some(short)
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

/// Tallies the counted notifications, and returns the rest to compare whole:
/// a count is one event, so one room, and only one not counted is read.
async fn listed_scoped(
	out: &mut Verification,
	services: &Services,
	user_id: &OwnedUserId,
	want: &mut Want,
	admin_room: Option<ShortRoomId>,
) -> List {
	let counts: Vec<u64> = services
		.pusher
		.notification_counts(user_id)
		.collect()
		.await;

	let mut have = List::new();
	for count in counts {
		if want.counted.remove(&count) {
			out.matched(DOMAIN);
			continue;
		}

		let Ok(notified) = services
			.pusher
			.get_notification(user_id, count)
			.await
		else {
			continue;
		};

		if Some(notified.sroomid) != admin_room {
			have.insert(count, serde_json::to_value(&notified).unwrap_or_default());
		}
	}

	for count in want.counted.drain() {
		out.missing(DOMAIN, format!("{user_id} at {count}"), "not listed");
	}

	have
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
