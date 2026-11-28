//! An imported MSC4354 sticky event stays sticky for the rest of its lifetime,
//! counted from when its origin sent it, as Synapse's `sticky_events` row
//! does; one whose lifetime ended before the import is not sticky.

use serde_json::{Value, json, value::to_raw_value};
use tuwunel_core::{
	Result,
	ruma::{
		EventId, MilliSecondsSinceUnixEpoch, UInt, events::room::message::RoomMessageEventContent,
	},
};
use tuwunel_matrix::{event::Sticky, pdu::PduBuilder};
use tuwunel_service::Services;

use super::{
	client::{Client, register},
	fixture::boot,
	import_pdu,
	timeline::append_message,
};

const TOKEN: &str = "import-sticky-alice-access-token-00";
const DURATION_MS: u64 = 3_600_000;

// Imported twice its lifetime after it was sent.
const LAPSED_MS: u64 = 7_200_000;

// `{"room":{"timeline":{"limit":1}}}`: only the section can carry the sticky events.
const ONE_EVENT: &str = "%7B%22room%22%3A%7B%22timeline%22%3A%7B%22limit%22%3A1%7D%7D%7D";

#[test]
fn imported_sticky_events_stay_sticky_for_their_lifetime() -> Result {
	boot("import-sticky", ["logging.enable=false"], exercise)
}

async fn exercise(services: &Services, base: &str) -> Result {
	let alice_id = register(services, "importsticky", TOKEN).await?;
	let alice = Client { services, base, token: TOKEN };
	let room = alice
		.create_room(&json!({ "preset": "private_chat" }))
		.await?;

	let now = MilliSecondsSinceUnixEpoch::now().get();
	let ago = |ms: u64| MilliSecondsSinceUnixEpoch(now.saturating_sub(UInt::new_saturating(ms)));
	let fresh = import_pdu(services, &alice_id, &room, sticky("fresh", ago(60_000))?).await?;
	let lapsed =
		import_pdu(services, &alice_id, &room, sticky("lapsed", ago(LAPSED_MS))?).await?;

	append_message(services, &alice_id, &room, &RoomMessageEventContent::text_plain("live"))
		.await?;

	let sync = alice
		.get(&format!("sync?timeout=0&filter={ONE_EVENT}"))
		.await?;
	let section = &sync["rooms"]["join"][room.as_str()]["msc4354_sticky"]["events"];

	assert!(find(section, &fresh), "an imported sticky event lost its stickiness: {section}");
	assert!(!find(section, &lapsed), "an expired imported event is sticky: {section}");

	Ok(())
}

fn sticky(body: &str, timestamp: MilliSecondsSinceUnixEpoch) -> Result<PduBuilder> {
	let content = json!({ "msgtype": "m.text", "body": body, "msc4354_sticky_key": body });

	Ok(PduBuilder {
		content: to_raw_value(&content)?.into(),
		timestamp: Some(timestamp),
		sticky: Some(Sticky { duration_ms: DURATION_MS }),
		..PduBuilder::default()
	})
}

fn find(events: &Value, event_id: &EventId) -> bool {
	events.as_array().is_some_and(|events| {
		events
			.iter()
			.any(|event| event["event_id"] == event_id.as_str())
	})
}
