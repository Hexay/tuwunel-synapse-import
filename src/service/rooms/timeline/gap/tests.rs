use std::time::Duration;

use ruma::{CanonicalJsonObject, EventId, OwnedEventId, RoomId, event_id, room_id, user_id};
use serde_json::json;
use tuwunel_core::{Result, config::Figment};
use tuwunel_matrix::pdu::{PduCount, PduId, RawPduId};

use super::{
	super::Service,
	GAP_COUNTS, GAP_EVENTS, GapReservation, Row, free_top,
	region::Region,
	retries::{Retries, next_delay},
};
use crate::{
	Services,
	test_utils::{fixture, pdu_json, with_field},
};

#[test]
fn a_reservation_holds_gap_events() {
	assert_eq!(GAP_EVENTS, 32768);
	assert_eq!(GapReservation::between(1000, 1000 + GAP_COUNTS).events(), GAP_EVENTS);
	assert_eq!(GapReservation::between(1000, 1005 + GAP_COUNTS).events(), 0, "taken by others");
}

#[test]
fn a_fill_never_writes_at_or_above_a_stored_event() {
	assert_eq!(free_top(Some(980), 990), 980, "a stale row's bound above an event");
	assert_eq!(free_top(Some(1000), 990), 990);
	assert_eq!(free_top(None, 990), 990);
}

#[test]
fn a_stalled_gap_waits_twice_as_long_each_time() {
	let minute = Duration::from_mins(1);
	assert_eq!(next_delay(None), minute);
	assert_eq!(next_delay(Some(minute)), Duration::from_mins(2));
	assert_eq!(next_delay(Some(Duration::from_hours(20))), Duration::from_hours(24));

	let retries = Retries::default();
	retries.record((1, 10), true);
	assert!(!retries.due((1, 10)), "a stalled gap waits");
	assert!(retries.due((1, 11)), "another gap does not");
	retries.record((1, 10), false);
	assert!(retries.due((1, 10)), "a gap that stored something is due at once");
}

#[tokio::test]
async fn a_gap_region_asks_for_every_missing_predecessor() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let (services, room) = (&fixture.services, room_id!("!region:localhost"));
	let shortroomid = gapped_room(services, room).await?;
	let (a, b, a0) =
		(event_id!("$a:localhost"), event_id!("$b:localhost"), event_id!("$a0:localhost"));

	// E follows the gap, lacking both A and B; A came in from a fill, lacking A0.
	store(services, shortroomid, room, event_id!("$e:localhost"), 1000, &[a, b]);
	store(services, shortroomid, room, a, 899, &[a0]);
	store(services, shortroomid, room, event_id!("$c:localhost"), 5, &[event_id!(
		"$z:localhost"
	)]);

	let region = services.timeline.gap_region(room, 10, 1000).await;
	let server = || "localhost".try_into().expect("a server name");
	assert_eq!(region, Region {
		lowest: Some(899),
		seeds: vec![(b.to_owned(), server()), (a0.to_owned(), server())],
	});

	Ok(())
}

#[tokio::test]
async fn a_fill_that_stores_nothing_keeps_the_gap_and_waits() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let (services, room) = (&fixture.services, room_id!("!stalled:localhost"));
	let shortroomid = gapped_room(services, room).await?;
	let timeline = &services.timeline;
	store(services, shortroomid, room, event_id!("$e:localhost"), 1000, &[event_id!(
		"$x:localhost"
	)]);
	mark(timeline, shortroomid, 1000, (10, 990, 1000));

	timeline
		.fill_history_gaps(room, PduCount::Normal(5000), 10)
		.await;
	assert_eq!(gaps(timeline, shortroomid).await, [((shortroomid, 1000), (10, 990, 1000))]);
	assert!(!timeline.gap_retries.due((shortroomid, 1000)));

	Ok(())
}

#[tokio::test]
async fn a_page_fills_at_most_two_gaps() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let (services, room) = (&fixture.services, room_id!("!pages:localhost"));
	let shortroomid = gapped_room(services, room).await?;
	let timeline = &services.timeline;
	let tops = [3000, 2000, 1000];
	for (top, lacks) in tops
		.into_iter()
		.zip(["$x1:localhost", "$x2:localhost", "$x3:localhost"])
	{
		let lacks: OwnedEventId = lacks.try_into()?;
		let event: OwnedEventId = format!("$e{top}:localhost").try_into()?;
		store(services, shortroomid, room, &event, top, &[&*lacks]);
		mark(timeline, shortroomid, top, (top - 500, top - 10, top));
	}

	let due = || tops.map(|top| timeline.gap_retries.due((shortroomid, top)));
	timeline
		.fill_history_gaps(room, PduCount::Normal(5000), 100)
		.await;
	assert_eq!(due(), [false, false, true], "the nearest two");

	timeline
		.fill_history_gaps(room, PduCount::Normal(5000), 100)
		.await;
	assert_eq!(due(), [false, false, false], "then the one not waiting");

	Ok(())
}

async fn gapped_room(services: &Services, room: &RoomId) -> Result<u64> {
	Ok(services
		.short
		.get_or_create_shortroomid(room)
		.await)
}

fn store(
	services: &Services,
	shortroomid: u64,
	room: &RoomId,
	event: &EventId,
	count: u64,
	prevs: &[&EventId],
) {
	let pdu = pdu_json(event, room, user_id!("@gap:localhost"), "m.room.message", &json!({}));
	let pdu: CanonicalJsonObject =
		serde_json::from_value(with_field(pdu, "prev_events", json!(prevs))).expect("an object");
	let pdu_id: RawPduId = PduId {
		shortroomid,
		count: PduCount::Normal(count),
	}
	.into();

	services
		.timeline
		.prepend_backfill_pdu(&pdu_id, room, event, 1, &pdu);
}

fn mark(timeline: &Service, shortroomid: u64, count: u64, row: Row) {
	timeline
		.db
		.roomcount_historygap
		.put((shortroomid, count), row);
}

async fn gaps(timeline: &Service, shortroomid: u64) -> Vec<((u64, u64), Row)> {
	use futures::StreamExt;
	use tuwunel_core::utils::stream::{ReadyExt, TryIgnore};

	timeline
		.db
		.roomcount_historygap
		.stream::<(u64, u64), Row>()
		.ignore_err()
		.ready_filter(|&((room, _), _)| room == shortroomid)
		.collect()
		.await
}
