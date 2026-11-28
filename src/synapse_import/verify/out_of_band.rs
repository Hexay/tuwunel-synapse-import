//! Rooms Synapse knows only through our users' memberships of other servers'
//! rooms (see rooms/out_of_band.rs): pending invites and knocks, which tuwunel
//! holds as memberships alone, and ended ones, which leave nothing to import.

use std::collections::{BTreeMap, BTreeSet};

use ruma::{RoomId, UserId};
use tuwunel_core::Result;

use super::{
	super::rooms::{ENDED, OUT_OF_BAND},
	Ctx,
	state::memberships,
};

/// A room Synapse knows only through pending invites or knocks, whose
/// memberships tuwunel must hold. False if it isn't one.
pub(super) async fn verify_out_of_band_only(ctx: &mut Ctx<'_>, room_id: &RoomId) -> Result<bool> {
	let has_state = ctx
		.source
		.rows("SELECT 1 FROM current_state_events WHERE room_id = $1 LIMIT 1", &[
			&room_id.as_str()
		])
		.await?;

	let mut members = BTreeMap::new();
	if has_state.is_empty() {
		add_out_of_band(ctx, room_id, &mut members).await?;
	}

	if members.is_empty() {
		return verify_ended(ctx, room_id).await;
	}

	memberships(ctx, room_id, &members).await;
	Ok(true)
}

/// A room Synapse knows only through invites or knocks that were rejected,
/// rescinded or retracted: tuwunel mustn't still show them pending, as it
/// would if a shadow import took them and the delta missed their end.
async fn verify_ended(ctx: &mut Ctx<'_>, room_id: &RoomId) -> Result<bool> {
	let rows = ctx
		.source
		.rows(&format!("SELECT user_id FROM ({ENDED}) e WHERE room_id = $1"), &[
			&room_id.as_str()
		])
		.await?;

	if rows.is_empty() {
		return Ok(false);
	}

	for row in &rows {
		let Ok(user_id) = <&UserId>::try_from(row.get::<_, &str>(0)) else {
			continue;
		};

		let state_cache = &ctx.services.state_cache;
		if state_cache.is_invited(user_id, room_id).await
			|| state_cache.is_knocked(user_id, room_id).await
		{
			ctx.out.differs(
				"memberships",
				format!("{user_id} in {room_id}"),
				"Synapse's invite or knock ended, tuwunel's is still pending",
			);
		} else {
			ctx.out.matched("memberships");
		}
	}

	Ok(true)
}

pub(super) async fn add_out_of_band(
	ctx: &Ctx<'_>,
	room_id: &RoomId,
	members: &mut BTreeMap<&str, BTreeSet<String>>,
) -> Result {
	let rows = ctx
		.source
		.rows(
			&format!("SELECT user_id, membership FROM ({OUT_OF_BAND}) o WHERE room_id = $1"),
			&[&room_id.as_str()],
		)
		.await?;

	for row in &rows {
		let membership = match row.get::<_, &str>(1) {
			| "invite" => "invite",
			| _ => "knock",
		};

		members
			.entry(membership)
			.or_default()
			.insert(row.get::<_, &str>(0).to_owned());
	}

	Ok(())
}
