//! Taking over another server's federation state (`--import-synapse`): its
//! peers already hold the EDUs it sent, and peers that backed off from it
//! while it was down must be told it's back.

use futures::TryStreamExt;
use ruma::{OwnedServerName, ServerName};
use tuwunel_core::{Result, implement, utils::string_from_bytes};

use super::Service;

const STARTUP_WAKE: &[u8] = b"sending_startup_wake\xFF";

/// Starts `server`'s EDU window after `count`: receipts and presence written up
/// to it aren't sent to it.
#[implement(Service)]
pub fn skip_edus_through(&self, server: &ServerName, count: u64) {
	self.db.set_latest_educount(server, count);
}

/// Has the next start send to `server` with nothing queued for it, which
/// carries pending EDUs and lets it resume sending to us.
#[implement(Service)]
pub fn wake_at_next_start(&self, server: &ServerName) {
	self.db.db["global"].insert(&startup_wake_key(server), []);
}

/// The servers marked by [`Service::wake_at_next_start`] that `owns` accepts,
/// unmarked as they are read.
#[implement(Service)]
pub(super) async fn take_startup_wakes(
	&self,
	owns: impl Fn(&ServerName) -> bool,
) -> Result<Vec<OwnedServerName>> {
	let global = &self.db.db["global"];
	let keys: Vec<Vec<u8>> = global
		.raw_keys_prefix(STARTUP_WAKE)
		.map_ok(<[u8]>::to_vec)
		.try_collect()
		.await?;

	let mut servers = Vec::new();
	for key in keys {
		let Ok(server) = string_from_bytes(&key[STARTUP_WAKE.len()..])
			.map_err(drop)
			.and_then(|name| OwnedServerName::try_from(name).map_err(drop))
		else {
			global.remove(&key);
			continue;
		};

		if owns(&server) {
			global.remove(&key);
			servers.push(server);
		}
	}

	Ok(servers)
}

fn startup_wake_key(server: &ServerName) -> Vec<u8> { [STARTUP_WAKE, server.as_bytes()].concat() }
