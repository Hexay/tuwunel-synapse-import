//! One-time and fallback keys Synapse still offers but tuwunel has handed out.
//! A one-time key gone from a device tuwunel still has was claimed; one gone
//! with its device can't be claimed again either, so both are deleted.

use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt;
use ruma::{OwnedDeviceId, OwnedUserId};
use tuwunel_core::Result;
use tuwunel_service::Services;

use super::{
	super::source::{Source, user_id},
	Key, Rollback,
};

type Device = (OwnedUserId, OwnedDeviceId);

pub(super) async fn compare(
	services: &Services,
	source: &Source,
	rollback: &mut Rollback,
) -> Result {
	one_time_keys(services, source, rollback).await?;
	fallback_keys(services, source, rollback).await
}

async fn one_time_keys(services: &Services, source: &Source, rollback: &mut Rollback) -> Result {
	let rows = source
		.rows("SELECT user_id, device_id, algorithm, key_id FROM e2e_one_time_keys_json", &[])
		.await?;

	let mut synapse: BTreeMap<Device, Vec<(String, String)>> = BTreeMap::new();
	for row in &rows {
		let Ok(user_id) = user_id(row, 0) else {
			continue;
		};

		let device_id: OwnedDeviceId = row.get::<_, String>(1).into();
		synapse
			.entry((user_id, device_id))
			.or_default()
			.push((row.get(2), row.get(3)));
	}

	for ((user_id, device_id), keys) in synapse {
		let held = services
			.users
			.one_time_key_ids(&user_id, &device_id)
			.await;

		for (algorithm, key_id) in keys {
			if !held.contains(&format!("{algorithm}:{key_id}")) {
				rollback.claimed_one_time_keys.push(Key {
					user_id: user_id.clone(),
					device_id: device_id.clone(),
					algorithm,
					key_id,
				});
			}
		}
	}

	Ok(())
}

/// Only keys Synapse has as unused; tuwunel replaces a fallback key when the
/// client uploads a new one, which leaves the algorithm unused again.
async fn fallback_keys(services: &Services, source: &Source, rollback: &mut Rollback) -> Result {
	let rows = source
		.rows(
			"SELECT user_id, device_id, algorithm, key_id FROM e2e_fallback_keys_json WHERE NOT \
			 used",
			&[],
		)
		.await?;

	for row in &rows {
		let Ok(user_id) = user_id(row, 0) else {
			continue;
		};

		let device_id: OwnedDeviceId = row.get::<_, String>(1).into();
		let algorithm: String = row.get(2);
		let unused: BTreeSet<String> = services
			.users
			.unused_fallback_key_algorithms(&user_id, &device_id)
			.map(|algorithm| algorithm.to_string())
			.collect()
			.await;

		if !unused.contains(&algorithm) {
			rollback.used_fallback_keys.push(Key {
				user_id,
				device_id,
				algorithm,
				key_id: row.get(3),
			});
		}
	}

	Ok(())
}
