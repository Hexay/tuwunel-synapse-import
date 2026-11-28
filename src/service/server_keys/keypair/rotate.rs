//! `federation.signing_key_rotate`: the stored key retires into this server's
//! own `old_verify_keys`, expired as of now, which `/_matrix/key/v2/server`
//! serves, so peers keep verifying the events it signed.

use std::sync::Arc;

use ruma::{
	MilliSecondsSinceUnixEpoch, OwnedServerSigningKeyId, ServerName,
	api::federation::discovery::{OldVerifyKey, ServerSigningKeys},
	serde::Base64,
	signatures::Ed25519KeyPair,
};
use tuwunel_core::{Err, Result, err};
use tuwunel_database::{Database, Json};

pub(super) fn retire(
	db: &Arc<Database>,
	server_name: &ServerName,
	stored: &Ed25519KeyPair,
	new_version: &str,
) -> Result {
	// Peers cache keys by ID: a new key under the old ID would fail their checks until it expired.
	if stored.version() == new_version {
		return Err!(Config(
			"signing_key_rotate",
			"signing_key_path holds a different key under the stored key's ID \
			 ed25519:{new_version}; a rotated key needs a new key ID"
		));
	}

	let map = &db["server_signingkeys"];
	let mut keys: ServerSigningKeys = match map.get_blocking(server_name.as_str().as_bytes()) {
		| Ok(val) => serde_json::from_slice(&val)
			.map_err(|e| err!(Database("server_signingkeys for {server_name}: {e}")))?,
		| Err(e) if e.is_not_found() =>
			ServerSigningKeys::new(server_name.to_owned(), MilliSecondsSinceUnixEpoch::now()),
		| Err(e) => return Err(e),
	};

	let key_id: OwnedServerSigningKeyId = format!("ed25519:{}", stored.version())
		.try_into()
		.map_err(|e| err!("signing key ID ed25519:{}: {e}", stored.version()))?;

	keys.verify_keys.remove(&key_id);
	keys.old_verify_keys.insert(
		key_id,
		OldVerifyKey::new(
			MilliSecondsSinceUnixEpoch::now(),
			Base64::new(stored.public_key().to_vec()),
		),
	);

	map.raw_put(server_name.as_str().as_bytes(), Json(&keys));
	Ok(())
}
