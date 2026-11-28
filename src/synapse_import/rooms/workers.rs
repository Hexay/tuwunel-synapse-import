//! Rooms imported side by side, each worker on its own connections to the one
//! Synapse snapshot. A room's import reads and writes only that room, and the
//! services it shares with other rooms serialise their own writes.

use std::{
	collections::{HashSet, VecDeque},
	iter::once,
	panic::resume_unwind,
	sync::Mutex,
	thread,
};

use ruma::{OwnedRoomId, OwnedUserId, RoomVersionId};
use serde_json::Value;
use tokio::runtime::Handle;
use tuwunel_core::{Result, err, info};
use tuwunel_service::Services;

use super::{
	super::{Report, shadow::Since, source::Source, stamp},
	room,
};

/// A room still to import, and its place in the whole list.
pub(super) struct Pending {
	pub(super) number: usize,
	pub(super) room_id: OwnedRoomId,
	pub(super) version: RoomVersionId,
	pub(super) public: bool,

	/// A delta's: only events past these positions are read again.
	pub(super) since: Option<Since>,
}

type Queue = Mutex<VecDeque<Pending>>;

pub(super) async fn import(
	services: &Services,
	source: &Source,
	rooms: Vec<Pending>,
	total: usize,
	workers: usize,
	erased: &HashSet<OwnedUserId>,
	report: &mut Report,
) -> Result {
	let workers = workers.clamp(1, rooms.len().max(1));
	let mut forks = Vec::with_capacity(workers.saturating_sub(1));
	for _ in 1..workers {
		forks.push(source.fork().await?);
	}

	let queue: Queue = Mutex::new(rooms.into());
	let handle = Handle::current();

	// Threads rather than joined futures: converting and hashing events is CPU-bound.
	let reports = tokio::task::block_in_place(|| {
		thread::scope(|scope| {
			let threads: Vec<_> = once(source)
				.chain(&forks)
				.map(|source| {
					let (queue, handle) = (&queue, &handle);
					scope.spawn(move || {
						handle.block_on(worker(services, source, queue, total, erased))
					})
				})
				.collect();

			threads
				.into_iter()
				.map(|thread| {
					thread
						.join()
						.unwrap_or_else(|panic| resume_unwind(panic))
				})
				.collect::<Result<Vec<_>>>()
		})
	})?;

	reports
		.iter()
		.try_for_each(|from| merge(report, from))
}

/// Takes rooms until none are left; an error empties the queue so the other
/// workers stop after their current room.
async fn worker(
	services: &Services,
	source: &Source,
	queue: &Queue,
	total: usize,
	erased: &HashSet<OwnedUserId>,
) -> Result<Report> {
	let mut report = Report::default();
	while let Some(room) = next(queue) {
		if let Err(e) = import_room(services, source, &room, total, erased, &mut report).await {
			lock(queue).clear();
			return Err(e);
		}
	}

	Ok(report)
}

async fn import_room(
	services: &Services,
	source: &Source,
	room: &Pending,
	total: usize,
	erased: &HashSet<OwnedUserId>,
	report: &mut Report,
) -> Result {
	let Pending { number, room_id, version, public, since } = room;
	info!("Importing room {room_id} ({number} of {total})");
	room::import(services, source, room_id, version, *since, erased, report).await?;

	if *public {
		services.directory.set_public(room_id, None);
		Report::count(&mut report.public_rooms);
	}

	stamp(services, &super::marker(room_id));
	Report::count(&mut report.rooms);
	Ok(())
}

fn next(queue: &Queue) -> Option<Pending> { lock(queue).pop_front() }

fn lock(queue: &Queue) -> std::sync::MutexGuard<'_, VecDeque<Pending>> {
	queue
		.lock()
		.unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Adds a worker's counts and skipped rows to `into`, whatever fields the
/// rooms phase touches; its flags stay `into`'s.
fn merge(into: &mut Report, from: &Report) -> Result {
	let serialize = |report: &Report| {
		serde_json::to_value(report).map_err(|e| err!("the import report: {e}"))
	};

	let mut sum = serialize(into)?;
	let Value::Object(from) = serialize(from)? else {
		return Ok(());
	};

	for (field, value) in from {
		match (sum.get_mut(&field), value) {
			| (Some(Value::Number(n)), Value::Number(add)) => {
				let total = n
					.as_u64()
					.unwrap_or(0)
					.saturating_add(add.as_u64().unwrap_or(0));
				*n = total.into();
			},
			| (Some(Value::Array(list)), Value::Array(add)) => list.extend(add),
			| _ => {},
		}
	}

	*into = serde_json::from_value(sum).map_err(|e| err!("the import report: {e}"))?;
	Ok(())
}

#[cfg(test)]
mod tests {
	use super::{super::super::Report, merge};

	#[test]
	fn merge_adds_counts_and_skips_and_keeps_flags() {
		let mut into = Report {
			dry_run: true,
			rooms: 2,
			events: 10,
			skipped: vec!["a".into()],
			..Report::default()
		};
		let from = Report {
			rooms: 3,
			events: 5,
			soft_failed: 1,
			skipped: vec!["b".into()],
			..Report::default()
		};

		merge(&mut into, &from).expect("reports merge");

		assert!(into.dry_run);
		assert_eq!((into.rooms, into.events, into.soft_failed), (5, 15, 1));
		assert_eq!(into.skipped, ["a", "b"]);
	}
}
