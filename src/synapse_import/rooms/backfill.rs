//! A delta's share of what Synapse backfilled since the shadow
//! (`shadow::backfill`): stored as outliers, then each timeline event older
//! than the room's oldest in tuwunel, at a position the shadow had read
//! (`events::older_than`), given its state and prepended, newest first.
//! Current state is left alone: the room's import resets it after.

use std::{collections::HashSet, pin::pin};

use futures::TryStreamExt;
use ruma::{OwnedUserId, RoomId, RoomVersionId};
use tuwunel_core::Result;
use tuwunel_service::Services;

use super::{
	super::{
		Report,
		shadow::{Since, held, oldest_depth},
		source::Source,
	},
	event_state::EventStates,
	events::{self, Placement, Rows},
};

#[expect(clippy::too_many_arguments)]
pub(super) async fn prepend(
	services: &Services,
	source: &Source,
	room_id: &RoomId,
	version: &RoomVersionId,
	since: Since,
	erased: &HashSet<OwnedUserId>,
	states: &mut EventStates,
	report: &mut Report,
) -> Result {
	let below = [since.backfilled_below];
	let rows = Rows {
		condition: "AND e.stream_ordering < $2",
		positions: &below,
	};

	events::store_outliers_where(services, source, room_id, version, rows, erased, report)
		.await?;

	// Without a timeline here yet, the room's whole timeline is older.
	let depth = oldest_depth(services, room_id)
		.await
		.unwrap_or(i64::MAX);

	let mut older = pin!(events::older_than(source, room_id, depth, since.read_up_to()).await?);
	while let Some(placement) = older.try_next().await? {
		let Placement {
			event_id,
			state_group,
			soft_failed,
			synapse_position: (topological, stream),
		} = placement;

		if held(services, event_id.as_str(), false).await {
			continue;
		}

		// Not stored when it couldn't be converted, which is already reported.
		let Ok(json) = services
			.timeline
			.get_outlier_pdu_json(&event_id)
			.await
		else {
			continue;
		};

		let pdu = services
			.timeline
			.get_outlier_pdu(&event_id)
			.await?;

		if states
			.state_before(services, source, &pdu, state_group, report)
			.await?
			.is_none()
		{
			continue;
		}

		if soft_failed {
			services
				.pdu_metadata
				.mark_event_soft_failed(&event_id);
			Report::count(&mut report.soft_failed);
			continue;
		}

		let pdu_id = services
			.timeline
			.prepend_imported_pdu(&pdu, &json)
			.await?;

		services.timeline.record_synapse_position(
			u64::from_be_bytes(pdu_id.shortroomid()),
			topological,
			stream,
			pdu_id.pdu_count(),
		);

		Report::count(&mut report.backfilled);
	}

	Ok(())
}
