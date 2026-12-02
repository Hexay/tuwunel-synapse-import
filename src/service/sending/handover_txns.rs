//! Appservice transactions another server hadn't had confirmed, handed over
//! whole: each is sent alone and under its original ID, as that server would
//! have resent it, so an appservice that processed it before the cutover drops
//! the resend as a retry. The first is made active for the next start; each
//! delivery claims the next. A batch finds its ID by the hash the dispatch
//! computes over it, so a batch that changed on the way (an event dropped at
//! startup, say) goes out under a fresh ID instead.

use futures::{StreamExt, TryStreamExt};
use tuwunel_core::{Result, implement, utils::calculate_hash};

use super::{Destination, SendingEvent, Service, data::QueueItem};
use crate::rooms::timeline::RawPduId;

const GROUP: &[u8] = b"sending_handover_group\xFF";
const TXN_ID: &[u8] = b"sending_handover_txnid\xFF";

/// One transaction to hand over whole, under `txn_id`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoverTxn {
	pub txn_id: String,
	pub pdu_ids: Vec<RawPduId>,
}

/// Records `txns`, already queued for `dest`, in place of what was recorded
/// for it: the first is made active, the rest wait their turn in order.
#[implement(Service)]
pub(super) async fn record_handover_txns(
	&self,
	dest: &Destination,
	txns: &[HandoverTxn],
) -> Result {
	let Destination::Appservice(appservice) = dest else {
		return Ok(());
	};

	let global = &self.db.db["global"];
	for prefix in [GROUP, TXN_ID] {
		let keys: Vec<Vec<u8>> = global
			.raw_keys_prefix(&scoped(prefix, appservice))
			.map_ok(<[u8]>::to_vec)
			.try_collect()
			.await?;

		keys.iter().for_each(|key| global.remove(key));
	}

	let txns = txns.iter().filter(|txn| !txn.pdu_ids.is_empty());
	for (seq, txn) in (0_u64..).zip(txns) {
		let pdu_ids = in_queue_order(&txn.pdu_ids);
		let hash = calculate_hash(pdu_ids.iter().map(RawPduId::as_bytes));
		global.insert(&txn_id_key(appservice, &hash), txn.txn_id.as_bytes());

		if seq == 0 {
			self.db
				.mark_as_active(queue_items(dest, &pdu_ids).iter());
		} else {
			let mut key = scoped(GROUP, appservice);
			key.extend_from_slice(&seq.to_be_bytes());
			global.insert(&key, encode(&pdu_ids));
		}
	}

	Ok(())
}

/// Claims the next recorded transaction of `dest` that is still queued,
/// making it active; `None` once none is left.
#[implement(Service)]
pub(super) async fn claim_handover_txn(
	&self,
	dest: &Destination,
) -> Result<Option<Vec<QueueItem>>> {
	let Destination::Appservice(appservice) = dest else {
		return Ok(None);
	};

	let global = &self.db.db["global"];
	let groups: Vec<(Vec<u8>, Vec<u8>)> = global
		.raw_stream_prefix(&scoped(GROUP, appservice))
		.map_ok(|(key, val)| (key.to_vec(), val.to_vec()))
		.try_collect()
		.await?;

	for (key, val) in groups {
		global.remove(&key);
		let items: Vec<QueueItem> = self
			.db
			.retain_queued(queue_items(dest, &decode(&val)))
			.collect()
			.await;

		if !items.is_empty() {
			self.db.mark_as_active(items.iter());
			return Ok(Some(items));
		}
	}

	Ok(None)
}

/// The original ID of the handed-over transaction whose batch hashes to
/// `hash`.
#[implement(Service)]
pub(super) async fn handover_txn_id(&self, appservice: &str, hash: &[u8]) -> Option<String> {
	let id = self.db.db["global"]
		.get(&txn_id_key(appservice, hash))
		.await
		.ok()?;

	String::from_utf8(id.to_vec()).ok()
}

#[implement(Service)]
pub(super) fn forget_handover_txn_id(&self, appservice: &str, hash: &[u8]) {
	self.db.db["global"].remove(&txn_id_key(appservice, hash));
}

/// The order a batch's rows are read in: by key, which ends in the PDU ID.
fn in_queue_order(pdu_ids: &[RawPduId]) -> Vec<RawPduId> {
	let mut pdu_ids = pdu_ids.to_vec();
	pdu_ids.sort_unstable_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
	pdu_ids
}

fn queue_items(dest: &Destination, pdu_ids: &[RawPduId]) -> Vec<QueueItem> {
	pdu_ids
		.iter()
		.map(|pdu_id| (dest.event_key(pdu_id), SendingEvent::Pdu(*pdu_id)))
		.collect()
}

fn scoped(prefix: &[u8], appservice: &str) -> Vec<u8> {
	[prefix, appservice.as_bytes(), b"\xFF"].concat()
}

fn txn_id_key(appservice: &str, hash: &[u8]) -> Vec<u8> {
	[scoped(TXN_ID, appservice).as_slice(), hash].concat()
}

/// Each ID behind its length: a backfilled one is longer.
fn encode(pdu_ids: &[RawPduId]) -> Vec<u8> {
	pdu_ids
		.iter()
		.flat_map(|pdu_id| {
			let bytes = pdu_id.as_bytes();
			let len = u8::try_from(bytes.len()).expect("a PDU ID is short");
			std::iter::once(len).chain(bytes.iter().copied())
		})
		.collect()
}

fn decode(mut val: &[u8]) -> Vec<RawPduId> {
	let mut pdu_ids = Vec::new();
	while let Some((&len, rest)) = val.split_first() {
		let Some((bytes, rest)) = rest.split_at_checked(usize::from(len)) else {
			break;
		};

		pdu_ids.extend(RawPduId::try_from_bytes(bytes));
		val = rest;
	}

	pdu_ids
}
