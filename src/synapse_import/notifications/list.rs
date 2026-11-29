//! The `/notifications` list brought up to Synapse's: what it lacks is added,
//! what Synapse has deleted since (a day after it notified) is removed, and
//! what's listed already stays. So a delta or a resume reads both lists rather
//! than rewriting them: on a large server that was most of a delta's time.
//! A push action row isn't changed once written, so a listed one is current.

use std::{
	collections::{HashMap, HashSet},
	future::ready,
	pin::pin,
};

use futures::{StreamExt, TryStreamExt};
use ruma::{OwnedUserId, UserId};
use tuwunel_core::{Result, info};
use tuwunel_service::Services;

use super::{Lookups, list_sql, notified};
use crate::{INDEXED_MARKER, Report, marker_present, source::Source, stamp};

pub(super) async fn list(services: &Services, source: &Source, report: &mut Report) -> Result {
	// Only a delta's scoped verify reads the by-room index; a plain import skips its writes.
	let indexed = report.shadow || report.delta;
	if indexed {
		index_once(services).await;
	}

	// Per user, what tuwunel lists and Synapse hasn't listed yet in this pass.
	let mut unmatched: HashMap<OwnedUserId, HashSet<u64>> = HashMap::new();
	let mut lookups = Lookups::default();
	let mut rows = pin!(source.stream(list_sql(), &[]).await?);
	while let Some(row) = rows.try_next().await? {
		match notified(services, &mut lookups, &row).await {
			| Ok((user_id, count, notified)) => {
				if !unmatched.contains_key(&user_id) {
					let listed = listed(services, &user_id).await;
					unmatched.insert(user_id.clone(), listed);
				}

				let was_listed = unmatched
					.get_mut(&user_id)
					.is_some_and(|counts| counts.remove(&count));

				match (was_listed, indexed) {
					| (true, _) => {},
					| (false, true) => services
						.pusher
						.import_indexed_notification(&user_id, count, &notified),
					| (false, false) => services
						.pusher
						.import_notification(&user_id, count, &notified),
				}

				Report::count(&mut report.notifications);
			},
			| Err(e) => report.skip(format!(
				"{}'s notification for {}: {e}",
				row.get::<_, &str>(0),
				row.get::<_, &str>(1)
			)),
		}
	}

	remove_dropped(services, unmatched).await;
	Ok(())
}

/// A list a binary without the by-room index imported (a shadow taken before
/// it, or a shadow resumed past it) is indexed whole, once.
async fn index_once(services: &Services) {
	if marker_present(services, INDEXED_MARKER) {
		return;
	}

	let indexed = services.pusher.index_notifications().await;
	info!("Notifications: indexed {indexed} already listed by room");
	stamp(services, INDEXED_MARKER);
}

async fn listed(services: &Services, user_id: &UserId) -> HashSet<u64> {
	services
		.pusher
		.notification_counts(user_id)
		.collect()
		.await
}

/// What Synapse no longer lists, of every local user, but for tuwunel's own
/// admin room.
async fn remove_dropped(services: &Services, mut unmatched: HashMap<OwnedUserId, HashSet<u64>>) {
	let admin_room = match services.admin.get_admin_room().await {
		| Ok(room_id) => services
			.short
			.get_shortroomid(&room_id)
			.await
			.ok(),
		| Err(_) => None,
	};

	let server_user = &*services.globals.server_user;
	let users: Vec<OwnedUserId> = services
		.users
		.stream()
		.filter(|user_id| ready(*user_id != server_user))
		.map(ToOwned::to_owned)
		.collect()
		.await;

	for user_id in users {
		let counts = match unmatched.remove(&user_id) {
			| Some(counts) => counts,
			| None => listed(services, &user_id).await,
		};

		for count in counts {
			let Ok(notified) = services
				.pusher
				.get_notification(&user_id, count)
				.await
			else {
				continue;
			};

			if Some(notified.sroomid) != admin_room {
				services
					.pusher
					.remove_notification(&user_id, count, notified.sroomid);
			}
		}
	}
}
