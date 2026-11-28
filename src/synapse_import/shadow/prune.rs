//! Before a delta reruns the phases: what Synapse deleted since the shadow
//! import is removed, and what a phase re-adds whole is cleared first.

use std::collections::{HashMap, HashSet};

use futures::StreamExt;
use ruma::{OwnedDeviceId, OwnedRoomAliasId, OwnedUserId, RoomId, UserId};
use tuwunel_core::Result;
use tuwunel_service::Services;

use super::{Watermark, tagged_rooms};
use crate::{Report, source::Source};

pub(super) async fn prune(
	services: &Services,
	source: &Source,
	watermark: &Watermark,
	report: &mut Report,
) -> Result {
	let devices = synapse_devices(source).await?;
	let server_user = &*services.globals.server_user;
	let users: Vec<OwnedUserId> = services
		.users
		.stream()
		.filter(|user_id| futures::future::ready(*user_id != server_user))
		.map(ToOwned::to_owned)
		.collect()
		.await;

	for user_id in &users {
		let kept = devices.get(user_id.as_str());
		prune_devices(services, user_id, kept, report).await;
		clear_resent(services, user_id).await;
	}

	prune_tags(services, source, watermark, report).await?;
	prune_backups(services, source, report).await?;
	prune_aliases(services, source, report).await
}

/// Devices Synapse no longer has go with everything keyed by them. Kept ones
/// lose their tokens, one-time keys and to-device inbox, which the sessions,
/// crypto and inbox phases put back as Synapse has them now: a key claimed
/// or a message delivered meanwhile must not be handed out again.
async fn prune_devices(
	services: &Services,
	user_id: &UserId,
	kept: Option<&HashSet<OwnedDeviceId>>,
	report: &mut Report,
) {
	let ours: Vec<OwnedDeviceId> = services
		.users
		.all_device_ids(user_id)
		.map(ToOwned::to_owned)
		.collect()
		.await;

	for device_id in &ours {
		if !kept.is_some_and(|kept| kept.contains(device_id)) {
			services
				.users
				.remove_device(user_id, device_id)
				.await;

			Report::count(&mut report.pruned_devices);
			continue;
		}

		services
			.users
			.remove_tokens(user_id, device_id)
			.await;

		services
			.users
			.remove_one_time_keys(user_id, device_id)
			.await;

		services
			.users
			.remove_to_device_events(user_id, device_id, None)
			.await;
	}
}

/// Pushers, delayed events and email bindings, which their phases re-add.
async fn clear_resent(services: &Services, user_id: &UserId) {
	let pushkeys: Vec<String> = services
		.pusher
		.get_pushkeys(user_id)
		.map(ToOwned::to_owned)
		.collect()
		.await;

	for pushkey in &pushkeys {
		services
			.pusher
			.delete_pusher(user_id, pushkey)
			.await;
	}

	services.delayed_events.remove_user(user_id).await;

	let emails: Vec<String> = services
		.threepid
		.get_bindings(user_id)
		.map(|binding| binding.address)
		.collect()
		.await;

	for email in &emails {
		services
			.threepid
			.del_binding(user_id, email)
			.await;
	}
}

/// Synapse deletes a room's tag rows, and the userdata phase only writes rooms
/// that still have some: rooms tagged at the shadow but not now are emptied.
async fn prune_tags(
	services: &Services,
	source: &Source,
	watermark: &Watermark,
	report: &mut Report,
) -> Result {
	let now = tagged_rooms(source).await?;
	for (user_id, room_id) in watermark.tagged.difference(&now) {
		let (Ok(user_id), Ok(room_id)) =
			(<&UserId>::try_from(user_id.as_str()), <&RoomId>::try_from(room_id.as_str()))
		else {
			continue;
		};

		if services
			.account_data
			.delete(Some(room_id), user_id, "m.tag".into())
			.await
			.is_ok()
		{
			report
				.pruned
				.push(format!("{user_id} {room_id} tags"));
		}
	}

	Ok(())
}

/// Synapse keeps a deleted backup version's row, marked.
async fn prune_backups(services: &Services, source: &Source, report: &mut Report) -> Result {
	let deleted = synapse_pairs(
		source,
		"SELECT user_id, CAST(version AS TEXT) FROM e2e_room_keys_versions WHERE deleted <> 0",
	)
	.await?;

	for (user_id, version) in &deleted {
		let Ok(user_id) = <&UserId>::try_from(user_id.as_str()) else {
			continue;
		};

		if services
			.key_backups
			.get_backup(user_id, version)
			.await
			.is_ok()
		{
			services
				.key_backups
				.delete_backup(user_id, version)
				.await;

			report
				.pruned
				.push(format!("{user_id} key backup {version}"));
		}
	}

	Ok(())
}

async fn prune_aliases(services: &Services, source: &Source, report: &mut Report) -> Result {
	let synapse: HashSet<String> = source
		.rows("SELECT room_alias FROM room_aliases", &[])
		.await?
		.iter()
		.map(|row| row.get(0))
		.collect();

	let server_name = services.globals.server_name();
	let gone: Vec<OwnedRoomAliasId> = services
		.alias
		.all_local_aliases()
		.filter_map(async |(_, localpart)| {
			let alias = format!("#{localpart}:{server_name}");
			(!synapse.contains(&alias))
				.then(|| OwnedRoomAliasId::try_from(alias).ok())
				.flatten()
		})
		.collect()
		.await;

	for alias in gone
		.iter()
		.filter(|alias| **alias != services.admin.admin_alias)
	{
		if services.alias.remove_alias(alias).await.is_ok() {
			report.pruned.push(format!("alias {alias}"));
		}
	}

	Ok(())
}

/// The session devices the sessions phase imports, by user.
async fn synapse_devices(source: &Source) -> Result<HashMap<String, HashSet<OwnedDeviceId>>> {
	let mut devices: HashMap<String, HashSet<OwnedDeviceId>> = HashMap::new();
	for (user_id, device_id) in synapse_pairs(
		source,
		"SELECT user_id, device_id FROM devices WHERE NOT coalesce(hidden, false)",
	)
	.await?
	{
		devices
			.entry(user_id)
			.or_default()
			.insert(device_id.into());
	}

	Ok(devices)
}

async fn synapse_pairs(source: &Source, sql: &str) -> Result<HashSet<(String, String)>> {
	Ok(source
		.rows(sql, &[])
		.await?
		.iter()
		.map(|row| (row.get(0), row.get(1)))
		.collect())
}
