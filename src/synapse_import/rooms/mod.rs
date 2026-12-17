//! Rooms: their events and state, aliases, the public room directory, and
//! which rooms users forgot.

mod backfill;
mod current;
mod event_state;
mod events;
mod forgotten;
mod gap_plan;
mod gaps;
mod out_of_band;
mod redactions;
mod relations;
mod room;
mod state;
#[cfg(test)]
mod tests;
mod workers;

use std::collections::HashSet;

use ruma::{OwnedRoomAliasId, OwnedRoomId, OwnedUserId, RoomId, RoomVersionId};
use tuwunel_core::{Result, err};
use tuwunel_matrix::room_version;
use tuwunel_service::Services;

use self::workers::Pending;
pub(crate) use self::{
	events::{convert, soft_failed, timeline},
	gap_plan::plan as plan_gap_fill,
	out_of_band::{ENDED, OUT_OF_BAND},
};
use super::{
	Report, marker_present,
	shadow::Window,
	source::{Source, user_id},
};
use crate::source::Row;

/// A delta (`window`) re-enters a room imported before only for the events
/// the window finds missing, and sets each room's directory listing to
/// Synapse's, whether or not it re-enters the room. Every room a delta
/// imports into is stamped entered (`shadow::delta_rooms`).
pub(super) async fn import(
	services: &Services,
	source: &Source,
	room_workers: usize,
	window: Option<&Window>,
	report: &mut Report,
) -> Result {
	let erased: HashSet<OwnedUserId> = source
		.rows("SELECT user_id FROM erased_users", &[])
		.await?
		.iter()
		.filter_map(|row| user_id(row, 0).ok())
		.collect();

	let rows = source
		.rows(
			"SELECT room_id, room_version, coalesce(is_public, false) FROM rooms ORDER BY \
			 room_id",
			&[],
		)
		.await?;

	let total = rows.len();
	let mut pending = Vec::with_capacity(total);
	for (i, row) in rows.into_iter().enumerate() {
		let room_id = OwnedRoomId::try_from(row.get::<_, &str>(0))
			.map_err(|e| err!("Synapse room ID {:?}: {e}", row.get::<_, &str>(0)));

		let Some(room_id) = report.keep("room", room_id) else {
			continue;
		};

		let public: bool = row.get(2);
		if window.is_some() && !public {
			services.directory.set_not_public(&room_id);
		}

		let since = match (marker_present(services, &marker(&room_id)), window) {
			| (false, window) => {
				if window.is_some() {
					Window::enter(services, &room_id);
				}
				None
			},
			| (true, Some(window)) if window.has(&room_id) => {
				Window::enter(services, &room_id);
				Report::count(&mut report.delta_rooms);
				Some(window.since)
			},
			| (true, _) => {
				// Publishing a room sends no event, so it needn't be in the window.
				if public {
					services.directory.set_public(&room_id, None);
					Report::count(&mut report.public_rooms);
				}

				continue;
			},
		};

		match room_version(row.get(1)) {
			| Ok(version) => pending.push(Pending {
				number: i.saturating_add(1),
				room_id,
				version,
				public,
				since,
			}),
			| Err(e) => report.skip(format!("room {room_id}: {e}")),
		}
	}

	let imported =
		workers::import(services, source, pending, total, room_workers, &erased, report).await;

	if report.orphan_thread_replies > 0 {
		report.skip(format!(
			"{} thread replies whose root isn't in their room's imported timeline, or roots no \
			 thread, were imported as plain messages",
			report.orphan_thread_replies
		));
	}

	imported?;
	out_of_band::import(services, source, report).await?;
	import_aliases(services, source, report).await?;
	forgotten::import(services, source, report).await
}

/// Per room as well as per phase, so a rerun doesn't redo finished rooms.
fn marker(room_id: &RoomId) -> String { format!("synapse_import_room:{room_id}") }

/// Synapse leaves the column empty for some rooms it only heard of, and has
/// served experimental versions tuwunel doesn't know.
pub(crate) fn room_version(version: Option<&str>) -> Result<RoomVersionId> {
	let version: RoomVersionId = version
		.ok_or_else(|| err!("Synapse doesn't record its room version"))?
		.try_into()
		.map_err(|e| err!("room version: {e}"))?;

	room_version::rules(&version)?;
	Ok(version)
}

async fn import_aliases(services: &Services, source: &Source, report: &mut Report) -> Result {
	let rows = source
		.rows("SELECT room_alias, room_id, creator FROM room_aliases ORDER BY room_alias", &[])
		.await?;

	for row in rows {
		match import_alias(services, &row).await {
			| Ok(()) => Report::count(&mut report.aliases),
			| Err(e) => report.skip(format!("alias {}: {e}", row.get::<_, &str>(0))),
		}
	}

	Ok(())
}

/// An alias without a recorded creator is the server's. A Synapse room
/// holding tuwunel's own admin alias is refused here. Each set adds a row to
/// the room's alias list, so an alias already there is left as it is, and one
/// Synapse moved since an earlier run leaves its old room's list first.
async fn import_alias(services: &Services, row: &Row) -> Result {
	let alias = OwnedRoomAliasId::try_from(row.get::<_, &str>(0)).map_err(|e| err!("{e}"))?;
	let room_id = OwnedRoomId::try_from(row.get::<_, &str>(1)).map_err(|e| err!("{e}"))?;
	let creator = match row.get::<_, Option<&str>>(2) {
		| Some(_) => user_id(row, 2)?,
		| None => services.globals.server_user.clone(),
	};

	if alias == services.admin.admin_alias {
		return Err(err!("it is tuwunel's admin room alias"));
	}

	match services.alias.resolve_local_alias(&alias).await {
		| Ok(current) if current == room_id => return Ok(()),
		| Ok(_) => {
			services.alias.remove_alias(&alias).await?;
		},
		| Err(_) => {},
	}

	services
		.alias
		.set_alias_by(&alias, &room_id, &creator)
}
