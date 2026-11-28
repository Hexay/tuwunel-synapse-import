//! Appservice registrations (bridges), from the files homeserver.yaml lists, so
//! their tokens keep working. Their ghost users came across with the accounts.
//! Each file is stored as written, so tuwunel also enforces Synapse's
//! `ip_range_whitelist`.

use std::{collections::HashSet, path::Path};

use futures::{StreamExt, future};
use ruma::api::appservice::Registration;
use serde_yaml::Value;
use tuwunel_core::{Result, err};
use tuwunel_service::Services;

use super::{Report, config::SynapseConfig};

/// MSC2409's unstable name for `receive_ephemeral`, which Synapse still
/// honours and older mautrix registrations use.
const UNSTABLE_EPHEMERAL: &str = "de.sorunome.msc2409.push_ephemeral";
const EPHEMERAL: &str = "receive_ephemeral";

/// Each file replaces what an earlier run (a shadow, a resumed phase)
/// registered under its ID, so rotated tokens and changed whitelists apply. A
/// registration no file registers now is removed, as one that fails to load
/// is, rather than keep working with what may be a revoked token.
pub(super) async fn import(
	services: &Services,
	config: &SynapseConfig,
	report: &mut Report,
) -> Result {
	let mut registered = HashSet::new();
	for file in &config.app_service_config_files {
		match register(services, file).await {
			| Ok(id) => {
				registered.insert(id);
				Report::count(&mut report.appservices);
			},
			| Err(e) => report.skip(format!("appservice {}: {e}", file.display())),
		}
	}

	let stale: Vec<String> = services
		.appservice
		.iter_db_ids()
		.filter_map(async |registration| {
			registration
				.ok()
				.map(|registration| registration.id)
		})
		.filter(|id| future::ready(!registered.contains(id)))
		.collect()
		.await;

	for id in &stale {
		services
			.appservice
			.unregister_appservice(id)
			.await?;
		report.pruned.push(format!("appservice {id}"));
	}

	Ok(())
}

async fn register(services: &Services, file: &Path) -> Result<String> {
	let contents = std::fs::read_to_string(file).map_err(|e| err!("cannot read it: {e}"))?;
	let yaml = stable_keys(&contents).map_err(|e| err!("cannot parse it: {e}"))?;
	let registration: Registration =
		serde_yaml::from_str(&yaml).map_err(|e| err!("cannot parse it: {e}"))?;

	services
		.appservice
		.register_appservice_yaml(&yaml)
		.await?;

	Ok(registration.id)
}

/// The registration with Synapse's unstable keys under their stable names.
pub(super) fn stable_keys(contents: &str) -> Result<String> {
	let mut yaml: Value = serde_yaml::from_str(contents)?;
	if let Some(map) = yaml.as_mapping_mut()
		&& !map.contains_key(EPHEMERAL)
		&& let Some(unstable) = map.remove(UNSTABLE_EPHEMERAL)
	{
		map.insert(EPHEMERAL.into(), unstable);
	}

	Ok(serde_yaml::to_string(&yaml)?)
}

#[cfg(test)]
mod tests {
	use ruma::api::appservice::Registration;

	use super::stable_keys;

	const BASE: &str =
		"id: b\nurl: null\nas_token: a\nhs_token: h\nsender_localpart: b\nnamespaces: {}\n";

	fn registration(extra: &str) -> (Registration, String) {
		let yaml = stable_keys(&format!("{BASE}{extra}")).expect("valid yaml");
		(serde_yaml::from_str(&yaml).expect("a registration"), yaml)
	}

	#[test]
	fn unstable_push_ephemeral_becomes_receive_ephemeral() {
		assert!(
			registration("de.sorunome.msc2409.push_ephemeral: true\n")
				.0
				.receive_ephemeral
		);
		assert!(
			registration("receive_ephemeral: true\n")
				.0
				.receive_ephemeral
		);
		assert!(!registration("").0.receive_ephemeral);
		assert!(
			!registration("receive_ephemeral: false\nde.sorunome.msc2409.push_ephemeral: true\n")
				.0
				.receive_ephemeral
		);
	}

	#[test]
	fn other_keys_are_kept_as_written() {
		let (_, yaml) = registration("ip_range_whitelist: [10.0.0.0/8]\n");
		assert!(yaml.contains("ip_range_whitelist"), "{yaml}");
	}
}
