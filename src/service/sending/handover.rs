//! Taking over another server's federation state (`--import-synapse`): its
//! peers already hold the EDUs it sent, and peers that backed off from it
//! while it was down must be told it's back. What it hadn't finished sending
//! is queued for the first start. Until then only the import writes these
//! queues, so each hand-over replaces what an earlier run queued.

use std::iter::once;

use futures::TryStreamExt;
use ruma::{OwnedServerName, ServerName};
use tuwunel_core::{Result, implement, utils::string_from_bytes};

use super::{Destination, EduBuf, HandoverTxn, SendingEvent, Service};
use crate::rooms::timeline::RawPduId;

const STARTUP_WAKE: &[u8] = b"sending_startup_wake\xFF";

/// Queues `txns` and then `rest` for `appservice` in place of what it had
/// queued. Each transaction goes out whole under its own ID, oldest first
/// (`handover_txns`); each delivery after them drains `rest` in queue order (by
/// room, then by event). Without transactions the first of `rest` is made
/// active, so the next start sends it.
#[implement(Service)]
pub async fn hand_over_appservice(
	&self,
	appservice: &str,
	txns: &[HandoverTxn],
	rest: &[RawPduId],
) -> Result {
	let dest = Destination::Appservice(appservice.to_owned());
	self.db.delete_all_requests_for(&dest).await?;

	let events: Vec<_> = txns
		.iter()
		.flat_map(|txn| txn.pdu_ids.iter())
		.chain(rest)
		.copied()
		.map(SendingEvent::Pdu)
		.collect();
	let keys = self
		.db
		.queue_requests(events.iter().map(|event| (event, &dest)));

	self.record_handover_txns(&dest, txns).await?;
	if txns.iter().all(|txn| txn.pdu_ids.is_empty())
		&& let Some(first) = keys
			.into_iter()
			.zip(events)
			.min_by(|a, b| a.0.cmp(&b.0))
	{
		self.db.mark_as_active(once(&first));
	}

	Ok(())
}

/// Queues each server's EDUs in place of every federation queue; the wakes
/// [`Service::wake_at_next_start`] marks send them.
#[implement(Service)]
pub async fn hand_over_edus<I>(&self, edus: I) -> Result
where
	I: IntoIterator<Item = (OwnedServerName, Vec<EduBuf>)> + Send,
{
	let queued: Vec<Destination> = self
		.db
		.queued_federation_destinations(|_| true)
		.try_collect()
		.await?;

	for dest in &queued {
		self.db.delete_all_requests_for(dest).await?;
	}

	for (server, edus) in edus {
		let dest = Destination::Federation(server);
		let events: Vec<_> = edus.into_iter().map(SendingEvent::Edu).collect();
		self.db
			.queue_requests(events.iter().map(|event| (event, &dest)));
	}

	Ok(())
}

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
