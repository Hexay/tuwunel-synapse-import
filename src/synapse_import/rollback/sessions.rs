//! Sessions and accounts: what tuwunel refreshed, removed or created.

use std::{
	collections::{BTreeSet, HashSet},
	time::{SystemTime, UNIX_EPOCH},
};

use futures::StreamExt;
use ruma::{OwnedDeviceId, OwnedUserId};
use tuwunel_core::Result;
use tuwunel_service::{Services, users::device::RefreshToken};

use super::{
	super::{
		Report, mas,
		mas::Mas,
		sessions::{Tokens, latest_tokens},
		source::{Source, user_id},
	},
	CarriedToken, Rollback, Session,
};

fn millis_since_epoch(at: SystemTime) -> Option<u64> {
	let millis = at.duration_since(UNIX_EPOCH).ok()?.as_millis();
	u64::try_from(millis).ok()
}

pub(super) async fn compare(
	services: &Services,
	source: &Source,
	mas: Option<&Mas>,
	rollback: &mut Rollback,
) -> Result {
	let mut scratch = Report::default();
	let synapse_users = synapse_users(source).await?;
	let synapse_devices = synapse_devices(source).await?;

	let tokens: Tokens = match mas {
		| Some(mas) => mas::sessions::tokens(mas, services, &mut scratch).await?,
		| None => latest_tokens(source, &mut scratch).await?,
	};

	for ((user_id, device_id), token) in tokens {
		let Some(refresh) = token
			.refresh
			.filter(|refresh| !refresh.is_empty())
		else {
			continue;
		};

		if !services
			.users
			.device_exists(&user_id, &device_id)
			.await
		{
			continue;
		}

		let current = matches!(
			services.users.classify_refresh_token(&refresh).await,
			RefreshToken::Current { user_id: ref user, device_id: ref device, .. }
				if *user == user_id && *device == device_id
		);
		if current {
			continue;
		}

		// With MAS, Synapse holds no tokens to write back.
		let carried = match mas {
			| Some(_) => None,
			| None =>
				services
					.users
					.current_access_token(&user_id, &device_id)
					.await,
		};

		if let Some((token, expires_at)) = carried {
			rollback.carried_tokens.push(CarriedToken {
				session: Session {
					user_id: user_id.clone(),
					device_id: device_id.clone(),
				},
				token,
				valid_until_ms: expires_at.and_then(millis_since_epoch),
			});
		}

		rollback
			.refreshed_sessions
			.push(Session { user_id, device_id });
	}

	for (user_id, device_id) in &synapse_devices {
		if synapse_users.contains(user_id)
			&& services.users.is_active(user_id).await
			&& !services
				.users
				.device_exists(user_id, device_id)
				.await
		{
			rollback.removed_sessions.push(Session {
				user_id: user_id.clone(),
				device_id: device_id.clone(),
			});
		}
	}

	new_sessions_and_users(services, &synapse_users, &synapse_devices, rollback).await;
	rollback.refreshed_sessions.sort();
	rollback.removed_sessions.sort();
	rollback
		.carried_tokens
		.sort_by(|a, b| a.session.cmp(&b.session));
	Ok(())
}

async fn new_sessions_and_users(
	services: &Services,
	synapse_users: &HashSet<OwnedUserId>,
	synapse_devices: &BTreeSet<(OwnedUserId, OwnedDeviceId)>,
	rollback: &mut Rollback,
) {
	let users: Vec<OwnedUserId> = services
		.users
		.stream()
		.map(ToOwned::to_owned)
		.collect()
		.await;

	// tuwunel creates appservice senders itself.
	let senders: HashSet<OwnedUserId> = services
		.appservice
		.read()
		.await
		.values()
		.map(|info| info.sender.clone())
		.collect();

	for user_id in users {
		if !services.globals.user_is_local(&user_id)
			|| user_id == services.globals.server_user
			|| !services.users.is_active(&user_id).await
		{
			continue;
		}

		if !synapse_users.contains(&user_id) && !senders.contains(&user_id) {
			rollback.new_users.push(user_id.clone());
		}

		let devices: Vec<OwnedDeviceId> = services
			.users
			.all_device_ids(&user_id)
			.map(ToOwned::to_owned)
			.collect()
			.await;

		for device_id in devices {
			if !synapse_devices.contains(&(user_id.clone(), device_id.clone())) {
				rollback
					.new_sessions
					.push(Session { user_id: user_id.clone(), device_id });
			}
		}
	}
}

async fn synapse_users(source: &Source) -> Result<HashSet<OwnedUserId>> {
	let rows = source.rows("SELECT name FROM users", &[]).await?;

	Ok(rows
		.iter()
		.filter_map(|row| user_id(row, 0).ok())
		.collect())
}

/// Hidden devices are Synapse's records of cross-signing keys, not sessions.
async fn synapse_devices(source: &Source) -> Result<BTreeSet<(OwnedUserId, OwnedDeviceId)>> {
	let rows = source
		.rows("SELECT user_id, device_id FROM devices WHERE NOT coalesce(hidden, false)", &[])
		.await?;

	Ok(rows
		.iter()
		.filter_map(|row| {
			let device_id: OwnedDeviceId = row.get::<_, String>(1).into();
			Some((user_id(row, 0).ok()?, device_id))
		})
		.collect())
}
