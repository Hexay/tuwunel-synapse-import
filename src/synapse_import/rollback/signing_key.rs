//! A signing key tuwunel rotated to (`signing_key_rotate`) since the import.
//! Events it signed with it verify only against a key Synapse serves, and
//! peers that cached tuwunel's key document hold Synapse's key as expired, so
//! Synapse must sign with tuwunel's key and keep the retired ones as old keys.

use std::collections::BTreeMap;

use ruma::api::federation::discovery::OldVerifyKey;
use serde::Serialize;
use tuwunel_core::Result;
use tuwunel_service::{Services, server_keys::read_synapse_key_file};

use crate::{Import, config::SynapseConfig};

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct SigningKeyChange {
	/// The key Synapse's `signing_key_path` holds, which tuwunel retired.
	pub synapse_key_id: String,

	/// The key tuwunel signs with: its `signing_key_path` file replaces
	/// Synapse's.
	pub tuwunel_key_id: String,

	/// `old_signing_keys` for homeserver.yaml: every key tuwunel retired.
	pub old_signing_keys: BTreeMap<String, OldSigningKey>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct OldSigningKey {
	pub key: String,
	pub expired_ts: u64,
}

pub(super) async fn compare(
	services: &Services,
	import: &Import,
) -> Result<Option<SigningKeyChange>> {
	let config = SynapseConfig::read(&import.synapse_config)?;
	let (_, synapse_version, _) = read_synapse_key_file(&config.signing_key_path)?;
	let retired = services
		.server_keys
		.signing_keys_for(services.globals.server_name())
		.await
		.map(|keys| keys.old_verify_keys)
		.unwrap_or_default()
		.into_iter()
		.map(|(key_id, old)| (key_id.to_string(), old_signing_key(&old)))
		.collect();

	Ok(change(&synapse_version, services.server_keys.keypair().version(), retired))
}

fn old_signing_key(old: &OldVerifyKey) -> OldSigningKey {
	OldSigningKey {
		key: old.key.encode(),
		expired_ts: old.expired_ts.get().into(),
	}
}

fn change(
	synapse_version: &str,
	tuwunel_version: &str,
	old_signing_keys: BTreeMap<String, OldSigningKey>,
) -> Option<SigningKeyChange> {
	(synapse_version != tuwunel_version).then(|| SigningKeyChange {
		synapse_key_id: format!("ed25519:{synapse_version}"),
		tuwunel_key_id: format!("ed25519:{tuwunel_version}"),
		old_signing_keys,
	})
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeMap;

	use super::{OldSigningKey, change};

	#[test]
	fn only_a_rotated_key_is_reported() {
		assert_eq!(change("a", "a", BTreeMap::new()), None);

		let retired = BTreeMap::from([("ed25519:a".to_owned(), OldSigningKey {
			key: "AAAA".to_owned(),
			expired_ts: 1_700_000_000_000,
		})]);
		let rotated = change("a", "b", retired).expect("a rotation is reported");
		assert_eq!(rotated.synapse_key_id, "ed25519:a");
		assert_eq!(rotated.tuwunel_key_id, "ed25519:b");
		assert_eq!(rotated.old_signing_keys["ed25519:a"].expired_ts, 1_700_000_000_000);
	}
}
