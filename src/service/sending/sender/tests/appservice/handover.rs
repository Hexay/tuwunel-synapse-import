use futures::StreamExt;
use tuwunel_core::Result;

use super::super::{
	Completion, SendingFutures, TransactionStatus, TransactionStatuses, WakeQueue,
	fixture::fixture,
};
use crate::{
	sending::{Destination, HandoverTxn, SendingEvent, Service, sender::dispatch::txn_hash},
	test_utils::pdu_id,
};

fn pdus(counts: &[u64]) -> Vec<SendingEvent> {
	counts
		.iter()
		.map(|count| SendingEvent::Pdu(pdu_id(*count)))
		.collect()
}

async fn active(sending: &Service, dest: &Destination) -> Vec<SendingEvent> {
	sending
		.db
		.active_requests_for(dest)
		.map(|(_, event)| event)
		.collect()
		.await
}

/// The appservice confirms the active batch; the next is selected.
async fn deliver(sending: &Service, dest: &Destination) {
	let keys = sending
		.db
		.active_requests_for(dest)
		.map(|(key, _)| key)
		.collect()
		.await;

	let completion = Completion {
		result: Ok(dest.clone()),
		keys,
		split: None,
	};
	let mut statuses: TransactionStatuses =
		[(dest.clone(), TransactionStatus::Running { tries: 0 })].into();

	sending
		.handle_response(
			completion,
			&mut SendingFutures::new(),
			&mut statuses,
			&mut WakeQueue::new(),
		)
		.await;
}

#[tokio::test]
async fn handed_over_transactions_go_out_whole_under_their_ids_then_the_rest() -> Result {
	let Some(fixture) = fixture(false, -1).await? else {
		return Ok(());
	};

	let sending = &fixture.services.sending;
	let id = "handover";
	let dest = Destination::Appservice(id.into());
	let txns = [
		HandoverTxn {
			txn_id: "57".into(),
			pdu_ids: vec![pdu_id(5), pdu_id(2)],
		},
		HandoverTxn {
			txn_id: "58".into(),
			pdu_ids: vec![pdu_id(3)],
		},
	];

	sending
		.hand_over_appservice(id, &txns, &[pdu_id(9), pdu_id(1)])
		.await?;

	let first = active(sending, &dest).await;
	assert_eq!(first, pdus(&[2, 5]));
	assert_eq!(
		sending
			.handover_txn_id(id, &txn_hash(&first))
			.await
			.as_deref(),
		Some("57")
	);
	assert_eq!(
		sending
			.handover_txn_id(id, &txn_hash(&pdus(&[2])))
			.await,
		None
	);
	assert_eq!(
		sending
			.handover_txn_id("other", &txn_hash(&first))
			.await,
		None
	);

	deliver(sending, &dest).await;
	let second = active(sending, &dest).await;
	assert_eq!(second, pdus(&[3]));
	assert_eq!(
		sending
			.handover_txn_id(id, &txn_hash(&second))
			.await
			.as_deref(),
		Some("58")
	);

	deliver(sending, &dest).await;
	let rest = active(sending, &dest).await;
	assert_eq!(rest, pdus(&[1, 9]));
	assert_eq!(
		sending
			.handover_txn_id(id, &txn_hash(&rest))
			.await,
		None
	);

	// A delta's hand-over replaces the records an earlier run left.
	sending
		.hand_over_appservice(id, &[], &[pdu_id(4)])
		.await?;

	assert_eq!(active(sending, &dest).await, pdus(&[4]));
	assert_eq!(
		sending
			.handover_txn_id(id, &txn_hash(&second))
			.await,
		None
	);
	deliver(sending, &dest).await;
	assert!(active(sending, &dest).await.is_empty());

	Ok(())
}

#[tokio::test]
async fn a_handed_over_transaction_gone_from_the_queue_is_passed_over() -> Result {
	let Some(fixture) = fixture(false, -1).await? else {
		return Ok(());
	};

	let sending = &fixture.services.sending;
	let id = "handover-gone";
	let dest = Destination::Appservice(id.into());
	let txns = [
		HandoverTxn {
			txn_id: "1".into(),
			pdu_ids: vec![pdu_id(1)],
		},
		HandoverTxn {
			txn_id: "2".into(),
			pdu_ids: vec![pdu_id(2)],
		},
		HandoverTxn {
			txn_id: "3".into(),
			pdu_ids: vec![pdu_id(3)],
		},
	];

	sending
		.hand_over_appservice(id, &txns, &[])
		.await?;

	sending.db.db["servernameevent_data"].remove(&dest.event_key(&pdu_id(2)));
	deliver(sending, &dest).await;
	assert_eq!(active(sending, &dest).await, pdus(&[3]));

	Ok(())
}
