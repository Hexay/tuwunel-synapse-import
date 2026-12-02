//! Each Synapse appservice's events it hadn't had confirmed, and those past
//! `appservice_stream_position` it hadn't yet put in a transaction.
//!
//! Only the registrations the appservices phase made from Synapse's files get
//! them: a config or `appservice_dir` registration is another bridge, even
//! under the same ID, and Synapse moves the stream position only while it has
//! an appservice, so without one the position is stale. Synapse resends an
//! unconfirmed transaction under its ID, and so does the first start
//! (`HandoverTxn`); the events past the position get fresh IDs.

use std::collections::HashSet;

use futures::{StreamExt, future};
use ruma::OwnedEventId;
use tuwunel_core::{Result, err};
use tuwunel_matrix::{Event as _, PduEvent};
use tuwunel_service::{
	Services,
	appservice::{RegistrationInfo, receivers},
	rooms::timeline::RawPduId,
	sending::HandoverTxn,
};

use super::super::{Report, source::Source};

/// A Synapse transaction: its ID and its events, in order.
pub(super) type Txn = (i64, Vec<OwnedEventId>);

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	let appservices = synapse_appservices(services).await;
	if appservices.is_empty() {
		return Ok(());
	}

	let tail = match stream_position(source).await? {
		| Some(position) => unprocessed(services, source, position).await?,
		| None => Vec::new(),
	};

	for appservice in &appservices {
		let id = appservice.registration.id.as_str();
		let txns = unconfirmed(source, id, report).await?;
		let mut interested = Vec::new();
		for pdu in &tail {
			if services
				.appservice
				.should_append_to(appservice, pdu)
				.await
			{
				interested.push(pdu.event_id().to_owned());
			}
		}

		let (txns, rest) = backlog(services, id, txns, interested, report).await;
		let queued = txns
			.iter()
			.map(|txn| txn.pdu_ids.len())
			.fold(rest.len(), usize::saturating_add);
		report.appservice_backlog = report.appservice_backlog.saturating_add(queued);

		services
			.sending
			.hand_over_appservice(id, &txns, &rest)
			.await?;
	}

	Ok(())
}

/// The registrations the appservices phase made, which it persists: it
/// removes any other, and a config one it can't replace is never persisted.
async fn synapse_appservices(services: &Services) -> Vec<RegistrationInfo> {
	// A resumed import that skips the appservices phase reaches this before
	// the boot-time load ends, which would leave every bridge without its
	// backlog.
	services.appservice.loaded().await;

	let persisted: HashSet<String> = services
		.appservice
		.iter_db_ids()
		.filter_map(|registration| future::ready(registration.ok().map(|r| r.id)))
		.collect()
		.await;

	receivers(&*services.appservice.read().await)
		.filter(|info| persisted.contains(&info.registration.id))
		.cloned()
		.collect()
}

/// `appservice`'s transactions, oldest first.
pub(super) async fn unconfirmed(
	source: &Source,
	appservice: &str,
	report: &mut Report,
) -> Result<Vec<Txn>> {
	let rows = source
		.rows(
			"SELECT txn_id, event_ids FROM application_services_txns WHERE as_id = $1 ORDER BY \
			 txn_id",
			&[&appservice],
		)
		.await?;

	let mut txns = Vec::new();
	for row in rows {
		let txn: i64 = row.get(0);
		let ids = serde_json::from_str::<Vec<OwnedEventId>>(row.get(1))
			.map_err(|e| err!("invalid event_ids: {e}"));
		if let Some(ids) = report.keep(format_args!("appservice {appservice} txn {txn}"), ids) {
			txns.push((txn, ids));
		}
	}

	Ok(txns)
}

/// How far Synapse had read the event stream for its appservices.
pub(super) async fn stream_position(source: &Source) -> Result<Option<i64>> {
	if !source
		.has_table("appservice_stream_position")
		.await?
	{
		return Ok(None);
	}

	let rows = source
		.rows("SELECT stream_ordering FROM appservice_stream_position", &[])
		.await?;

	Ok(rows
		.first()
		.and_then(|row| row.get::<_, Option<i64>>(0)))
}

/// The timeline events past `position`, in Synapse's order.
async fn unprocessed(
	services: &Services,
	source: &Source,
	position: i64,
) -> Result<Vec<PduEvent>> {
	let rows = source
		.rows(
			"SELECT event_id FROM events WHERE stream_ordering > $1 AND NOT outlier ORDER BY \
			 stream_ordering",
			&[&position],
		)
		.await?;

	let mut pdus = Vec::new();
	for row in rows {
		let Ok(event_id) = OwnedEventId::try_from(row.get::<_, &str>(0)) else {
			continue;
		};

		if let Ok(pdu) = services.timeline.get_pdu(&event_id).await {
			pdus.push(pdu);
		}
	}

	Ok(pdus)
}

/// The transactions to hand over whole, then the rest, each event once. A
/// transaction keeps its ID only with each of its events stored and in no
/// earlier one: otherwise the appservice would get other events under an ID
/// it may have seen, so they join the rest. Those the import didn't store
/// (Synapse rejected them) are counted in the report.
async fn backlog(
	services: &Services,
	appservice: &str,
	txns: Vec<Txn>,
	tail: Vec<OwnedEventId>,
	report: &mut Report,
) -> (Vec<HandoverTxn>, Vec<RawPduId>) {
	let mut lookup = Lookup {
		services,
		seen: HashSet::new(),
		missing: 0,
	};
	let mut whole = Vec::new();
	let mut rest = Vec::new();
	for (txn_id, event_ids) in txns {
		match lookup.pdu_ids(event_ids).await {
			| (pdu_ids, true) if !pdu_ids.is_empty() =>
				whole.push(HandoverTxn { txn_id: txn_id.to_string(), pdu_ids }),
			| (pdu_ids, _) => rest.extend(pdu_ids),
		}
	}

	rest.extend(lookup.pdu_ids(tail).await.0);
	if lookup.missing > 0 {
		report.skip(format!(
			"appservice {appservice}: {} events Synapse hadn't delivered to it aren't in the \
			 timeline; the rest of their transactions go out under new IDs",
			lookup.missing
		));
	}

	(whole, rest)
}

struct Lookup<'a> {
	services: &'a Services,
	seen: HashSet<OwnedEventId>,
	missing: usize,
}

impl Lookup<'_> {
	/// Each new event's ID in the timeline, and whether every event was new
	/// and found.
	async fn pdu_ids(&mut self, event_ids: Vec<OwnedEventId>) -> (Vec<RawPduId>, bool) {
		let mut whole = true;
		let mut pdu_ids = Vec::new();
		for event_id in event_ids {
			if !self.seen.insert(event_id.clone()) {
				whole = false;
				continue;
			}

			match self.services.timeline.get_pdu_id(&event_id).await {
				| Ok(pdu_id) => pdu_ids.push(pdu_id),
				| Err(_) => {
					whole = false;
					self.missing = self.missing.saturating_add(1);
				},
			}
		}

		(pdu_ids, whole)
	}
}
