//! Work Synapse hadn't finished sending, queued for tuwunel's first start:
//! each appservice's events it hadn't confirmed, and the to-device messages
//! for other servers. Unsent device-list updates need nothing here, since
//! `device_lists.rs` has every peer resync our users' devices.
//!
//! Synapse deletes an appservice transaction once the appservice confirms
//! it, so every row left in `application_services_txns` is unconfirmed; past
//! `appservice_stream_position` are the events it hadn't yet put in one, which
//! it would have on its next start. Each event is queued once, replacing what
//! an earlier run queued, so a delta drops what was confirmed since the shadow.

use std::collections::{BTreeMap, HashSet};

use ruma::{OwnedEventId, OwnedServerName};
use serde_json::{Value, json};
use tuwunel_core::{Result, err};
use tuwunel_service::{
	Services,
	appservice::{RegistrationInfo, receivers},
	rooms::timeline::RawPduId,
	sending::EduBuf,
};

use super::{Report, source::Source};

/// Synapse's tracing context, which it stores with each EDU but never sends.
const OPENTRACING: &str = "org.matrix.opentracing_context";

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	let appservices: Vec<RegistrationInfo> = receivers(&*services.appservice.read().await)
		.cloned()
		.collect();

	let position = stream_position(source).await?;
	for appservice in &appservices {
		let id = &appservice.registration.id;
		let mut event_ids = unconfirmed(source, id, report).await?;
		if let Some(position) = position {
			event_ids.extend(unprocessed(services, source, appservice, position).await?);
		}

		let pdu_ids = pdu_ids(services, id, event_ids, report).await;
		report.appservice_backlog = report
			.appservice_backlog
			.saturating_add(pdu_ids.len());

		services
			.sending
			.hand_over_appservice(id, &pdu_ids)
			.await?;
	}

	let edus = to_device(source, report).await?;
	services.sending.hand_over_edus(edus).await
}

/// The events in `appservice`'s transactions, oldest first.
pub(super) async fn unconfirmed(
	source: &Source,
	appservice: &str,
	report: &mut Report,
) -> Result<Vec<OwnedEventId>> {
	let rows = source
		.rows(
			"SELECT txn_id, event_ids FROM application_services_txns WHERE as_id = $1 ORDER BY \
			 txn_id",
			&[&appservice],
		)
		.await?;

	let mut event_ids = Vec::new();
	for row in rows {
		let txn: i64 = row.get(0);
		let ids = serde_json::from_str::<Vec<OwnedEventId>>(row.get(1))
			.map_err(|e| err!("invalid event_ids: {e}"));
		if let Some(ids) = report.keep(format_args!("appservice {appservice} txn {txn}"), ids) {
			event_ids.extend(ids);
		}
	}

	Ok(event_ids)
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

/// The events past `position` that `appservice` is interested in.
async fn unprocessed(
	services: &Services,
	source: &Source,
	appservice: &RegistrationInfo,
	position: i64,
) -> Result<Vec<OwnedEventId>> {
	let rows = source
		.rows(
			"SELECT event_id FROM events WHERE stream_ordering > $1 AND NOT outlier ORDER BY \
			 stream_ordering",
			&[&position],
		)
		.await?;

	let mut event_ids = Vec::new();
	for row in rows {
		let Ok(event_id) = OwnedEventId::try_from(row.get::<_, &str>(0)) else {
			continue;
		};

		let Ok(pdu) = services.timeline.get_pdu(&event_id).await else {
			continue;
		};

		if services
			.appservice
			.should_append_to(appservice, &pdu)
			.await
		{
			event_ids.push(event_id);
		}
	}

	Ok(event_ids)
}

/// Each event's ID in the timeline, first occurrence only; those the import
/// didn't store (Synapse rejected them) are counted in the report.
async fn pdu_ids(
	services: &Services,
	appservice: &str,
	event_ids: Vec<OwnedEventId>,
	report: &mut Report,
) -> Vec<RawPduId> {
	let mut seen = HashSet::new();
	let mut pdu_ids = Vec::new();
	let mut missing = 0_usize;
	for event_id in event_ids {
		if !seen.insert(event_id.clone()) {
			continue;
		}

		match services.timeline.get_pdu_id(&event_id).await {
			| Ok(pdu_id) => pdu_ids.push(pdu_id),
			| Err(_) => missing = missing.saturating_add(1),
		}
	}

	if missing > 0 {
		report.skip(format!(
			"appservice {appservice}: {missing} events Synapse hadn't delivered to it aren't in \
			 the timeline"
		));
	}

	pdu_ids
}

/// Each server's queued to-device messages, oldest first, as the EDUs
/// Synapse would have sent.
async fn to_device(
	source: &Source,
	report: &mut Report,
) -> Result<BTreeMap<OwnedServerName, Vec<EduBuf>>> {
	let rows = source
		.rows(
			"SELECT destination, messages_json FROM device_federation_outbox ORDER BY stream_id",
			&[],
		)
		.await?;

	let mut edus: BTreeMap<OwnedServerName, Vec<EduBuf>> = BTreeMap::new();
	for row in rows {
		let destination: &str = row.get(0);
		let edu = OwnedServerName::try_from(destination)
			.map_err(|e| err!("invalid destination: {e}"))
			.and_then(|server| to_device_edu(row.get(1)).map(|edu| (server, edu)));

		if let Some((server, edu)) = report.keep(format_args!("to-device for {destination}"), edu)
		{
			edus.entry(server).or_default().push(edu);
			Report::count(&mut report.to_device_outbound);
		}
	}

	Ok(edus)
}

/// An `m.direct_to_device` EDU around the content Synapse stored.
pub(super) fn to_device_edu(messages_json: &str) -> Result<EduBuf> {
	let mut content: Value = serde_json::from_str(messages_json)?;
	let object = content
		.as_object_mut()
		.ok_or_else(|| err!("not an object"))?;

	object.remove(OPENTRACING);
	if !object.contains_key("messages") {
		return Err(err!("no messages"));
	}

	let mut buf = EduBuf::new();
	serde_json::to_writer(
		&mut buf,
		&json!({"edu_type": "m.direct_to_device", "content": content}),
	)?;

	Ok(buf)
}

#[cfg(test)]
mod tests;
