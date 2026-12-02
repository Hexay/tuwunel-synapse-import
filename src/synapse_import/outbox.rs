//! Work Synapse hadn't finished sending, queued for tuwunel's first start:
//! each appservice's events it hadn't confirmed, and the to-device messages
//! for other servers. Unsent device-list updates need nothing here, since
//! `device_lists.rs` has every peer resync our users' devices.
//!
//! Synapse deletes an appservice transaction once the appservice confirms
//! it, so every row left in `application_services_txns` is unconfirmed; past
//! `appservice_stream_position` are the events it hadn't yet put in one, which
//! it would have on its next start (`appservice`). Each event is queued once,
//! replacing what an earlier run queued, so a delta drops what was confirmed
//! since the shadow.

mod appservice;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;

use ruma::OwnedServerName;
use serde_json::{Value, json};
use tuwunel_core::{Result, err};
use tuwunel_service::{Services, sending::EduBuf};

use super::{Report, source::Source};

/// Synapse's tracing context, which it stores with each EDU but never sends.
const OPENTRACING: &str = "org.matrix.opentracing_context";

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	appservice::import(services, source, report).await?;

	let edus = to_device(source, report).await?;
	services.sending.hand_over_edus(edus).await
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
