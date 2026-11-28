//! The `/notifications` list: each push action of Synapse's that notified is
//! listed for its user at its event, with the same time, room, tag and
//! actions; tuwunel lists nothing else, but for its own admin room.

use std::{
	collections::{BTreeMap, BTreeSet},
	pin::pin,
};

use futures::{StreamExt, TryStreamExt};
use ruma::OwnedUserId;
use serde_json::Value;
use tuwunel_core::Result;

use super::{
	super::notifications::{Lookups, list_sql, notified},
	Ctx, Verification,
};

const DOMAIN: &str = "notifications";

/// A user's list, by event count, as JSON (tuwunel's `Notified` has no `Eq`).
pub(super) type List = BTreeMap<u64, Value>;

pub(super) async fn verify(ctx: &mut Ctx<'_>) -> Result {
	let services = ctx.services;
	let mut expected: BTreeMap<OwnedUserId, List> = BTreeMap::new();
	let mut lookups = Lookups::default();
	let mut rows = pin!(ctx.source.stream(&list_sql(false), &[]).await?);
	while let Some(row) = rows.try_next().await? {
		match notified(services, &mut lookups, &row).await {
			| Ok((user_id, count, notified)) =>
				_ = expected
					.entry(user_id)
					.or_default()
					.insert(count, serde_json::to_value(&notified)?),
			| Err(e) => ctx.out.excuse(
				DOMAIN,
				format!("{} {}", row.get::<_, &str>(0), row.get::<_, &str>(1)),
				e,
			),
		}
	}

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
		let have: List = services
			.pusher
			.get_notifications(&user_id, None)
			.filter(|(_, notified)| std::future::ready(Some(notified.sroomid) != admin_room))
			.map(|(count, notified)| (count, serde_json::to_value(&notified).unwrap_or_default()))
			.collect()
			.await;

		let want = expected.remove(&user_id).unwrap_or_default();
		compare(&mut ctx.out, &user_id, &want, &have);
	}

	Ok(())
}

pub(super) fn compare(out: &mut Verification, user_id: &OwnedUserId, want: &List, have: &List) {
	for (count, notified) in want {
		let subject = format!("{user_id} at {count}");
		match have.get(count) {
			| Some(have) if have == notified => out.matched(DOMAIN),
			| Some(have) => out.differs(DOMAIN, subject, fields(notified, have)),
			| None => out.missing(DOMAIN, subject, "not listed"),
		}
	}

	for count in have
		.keys()
		.filter(|count| !want.contains_key(*count))
	{
		out.extra(DOMAIN, format!("{user_id} at {count}"), "not in Synapse's list");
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
