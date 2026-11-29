//! `--import-shadow` imports a running Synapse from one consistent snapshot
//! and records where its streams stood; `--import-delta`, with Synapse
//! stopped, brings that database up to date at cutover.
//!
//! The delta reruns every phase. Rooms take only the events tuwunel doesn't
//! hold yet (`window`), and the history Synapse backfilled since (`backfill`);
//! every other phase is idempotent and re-applied whole, after `prune` removes
//! what Synapse deleted since. What a delta can't carry over refuses it before
//! anything is written (`refusals`). The design and its limits: migrator
//! research/lanes/r3-shadow.md.

mod backfill;
mod prune;
mod refusals;
mod window;

use std::collections::BTreeSet;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tuwunel_core::{Err, Result, err, info};
use tuwunel_service::Services;

pub(super) use self::{
	backfill::oldest_depth,
	window::{Since, Window, delta_rooms, held},
};
use super::{
	INDEXED_MARKER, Import, Report, STARTED_MARKER, marker_present,
	source::{Dialect, Source},
	stamp,
};

/// Stamped in place of the finished marker once a shadow import completes.
const SHADOW_MARKER: &str = "synapse_import_shadow";
const WATERMARK: &str = "synapse_import_shadow_watermark";
const PREPARED_MARKER: &str = "synapse_import_delta_prepared";

/// Where Synapse's streams stood in the shadow's snapshot.
#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Watermark {
	pub(super) events_max: i64,
	pub(super) events_min: i64,

	/// The lowest event writer's position (`window::persisted_position`).
	#[serde(default)]
	pub(super) events_persisted: Option<i64>,

	/// Outliers Synapse later moved into a timeline are numbered in this
	/// stream, not by their event's position.
	pub(super) ex_outlier_max: i64,

	pub(super) erased: BTreeSet<String>,

	/// (user, room) pairs with tags: tuwunel also copies tags into an
	/// upgraded room itself, which a delta must leave alone.
	pub(super) tagged: BTreeSet<(String, String)>,
}

/// What a database holds of the shadow workflow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Held {
	Nothing,
	/// A plain import that stopped partway.
	Plain,
	/// A shadow import, stopped partway or finished.
	Shadow {
		finished: bool,
	},
}

/// Refuses a combination of database and flags the shadow workflow doesn't
/// allow, before anything is read from Synapse. The watermark is written
/// first, so it marks a shadow that stopped partway too.
pub(super) fn check_mode(services: &Services, import: &Import) -> Result {
	let held = if marker_present(services, WATERMARK) {
		Held::Shadow {
			finished: marker_present(services, SHADOW_MARKER),
		}
	} else if marker_present(services, STARTED_MARKER) {
		Held::Plain
	} else {
		Held::Nothing
	};

	match mode_refusal(held, import.shadow, import.delta) {
		| Some(refusal) => Err!("{refusal}"),
		| None => Ok(()),
	}
}

/// Whether a shadow import, finished or not, was ever started here.
pub(super) fn present(services: &Services) -> bool { marker_present(services, WATERMARK) }

fn mode_refusal(held: Held, shadow: bool, delta: bool) -> Option<&'static str> {
	match (held, shadow, delta) {
		| (Held::Shadow { .. }, false, true)
		| (Held::Nothing | Held::Plain, false, false)
		| (Held::Shadow { finished: false } | Held::Nothing, true, false) => None,
		| (Held::Nothing | Held::Plain, _, true) => Some(
			"--import-delta brings an --import-shadow database up to date; this database holds \
			 no shadow import",
		),
		| (Held::Shadow { finished: true }, _, false) => Some(
			"This database holds a shadow import: stop Synapse, then run --import-delta to \
			 finish it",
		),
		| (Held::Shadow { finished: false }, false, false) => Some(
			"A shadow import into this database stopped partway: while Synapse still serves, \
			 run --import-shadow --import-resume; or stop Synapse and run --import-delta",
		),
		| (Held::Plain, true, false) => Some(
			"A plain import into this database stopped partway, from a stopped Synapse; resume \
			 it with --import-resume, or shadow-import into a new database",
		),
		| (_, true, true) => Some("--import-shadow and --import-delta are separate runs"),
	}
}

/// SQLite is read as an immutable file, which a running Synapse's is not:
/// commits still in its `-wal` are missed, and a checkpoint mid-import mixes
/// two points in time.
pub(super) async fn check_source(source: &Source, import: &Import) -> Result {
	if !import.shadow || source.dialect() != Dialect::Sqlite {
		return Ok(());
	}

	if let Some(clients) = source.other_clients().await? {
		return Err!(
			"--import-shadow can't read a running SQLite Synapse ({clients}). Shadow-import a \
			 copy instead (sqlite3 homeserver.db \".backup copy.db\"), then run --import-delta \
			 on the real file once Synapse is stopped"
		);
	}

	Ok(())
}

/// Records the snapshot's stream positions, once: a resumed shadow keeps the
/// first run's, the oldest its phases may have read. Tagged rooms are added
/// to on every run, since each run's userdata phase may import more.
pub(super) async fn record(services: &Services, source: &Source) -> Result {
	if let Ok(mut watermark) = watermark(services) {
		watermark
			.tagged
			.extend(tagged_rooms(source).await?);
		return store(services, &watermark);
	}

	let events = source
		.rows(
			"SELECT coalesce(max(stream_ordering), 0), coalesce(min(stream_ordering), 0) FROM \
			 events",
			&[],
		)
		.await?;

	let ex_outlier = source
		.rows("SELECT coalesce(max(event_stream_ordering), 0) FROM ex_outlier_stream", &[])
		.await?;

	let watermark = Watermark {
		events_max: events.first().map_or(0, |row| row.get(0)),
		events_min: events.first().map_or(0, |row| row.get(1)),
		events_persisted: window::persisted_position(source).await?,
		ex_outlier_max: ex_outlier.first().map_or(0, |row| row.get(0)),
		erased: erased_users(source).await?,
		tagged: tagged_rooms(source).await?,
	};

	info!(?watermark, "Shadow import: recorded Synapse's stream positions");
	store(services, &watermark)
}

fn store(services: &Services, watermark: &Watermark) -> Result {
	let json = serde_json::to_vec(watermark)?;
	services.db["global"].insert(WATERMARK.as_bytes(), json);
	Ok(())
}

pub(super) fn finish_shadow(services: &Services) { stamp(services, SHADOW_MARKER); }

/// Synapse's last event position when the shadow import began, if there was
/// one.
pub(super) fn events_max(services: &Services) -> Option<i64> {
	watermark(services)
		.ok()
		.map(|watermark| watermark.events_max)
}

fn watermark(services: &Services) -> Result<Watermark> {
	let json = services.db["global"]
		.get_blocking(WATERMARK.as_bytes())
		.map_err(|e| err!("The shadow import's stream positions: {e}"))?;

	serde_json::from_slice(&json).map_err(|e| err!("The shadow import's stream positions: {e}"))
}

/// Refuses what a delta can't carry over, then removes what Synapse deleted
/// and clears the phases' markers so each runs again. Once only: a rerun of an
/// interrupted delta continues from the first unfinished phase.
pub(super) async fn prepare(
	services: &Services,
	source: &Source,
	report: &mut Report,
) -> Result<Window> {
	let watermark = watermark(services)?;
	if !marker_present(services, PREPARED_MARKER) {
		refusals::check(services, source, &watermark).await?;
		info!("Delta: removing what Synapse deleted since the shadow import");
		prune::prune(services, source, &watermark, report).await?;
		clear_phase_markers(services).await;
		stamp(services, PREPARED_MARKER);
	}

	Window::find(services, source, &watermark).await
}

pub(super) async fn erased_users(source: &Source) -> Result<BTreeSet<String>> {
	Ok(source
		.rows("SELECT user_id FROM erased_users", &[])
		.await?
		.iter()
		.map(|row| row.get::<_, String>(0))
		.collect())
}

pub(super) async fn tagged_rooms(source: &Source) -> Result<BTreeSet<(String, String)>> {
	Ok(source
		.rows("SELECT DISTINCT user_id, room_id FROM room_tags", &[])
		.await?
		.iter()
		.map(|row| (row.get(0), row.get(1)))
		.collect())
}

/// Every `synapse_import_<phase>` marker; rooms, the shadow's own, the media
/// pre-sync's and the notification index's are kept.
async fn clear_phase_markers(services: &Services) {
	const KEEP: [&str; 5] = [
		"synapse_import_room:",
		"synapse_import_shadow",
		"synapse_import_delta",
		"synapse_import_media_presync",
		INDEXED_MARKER,
	];

	let global = &services.db["global"];
	let phases: Vec<Vec<u8>> = global
		.raw_keys_prefix(b"synapse_import_")
		.filter_map(async |key| key.ok().map(<[u8]>::to_vec))
		.collect()
		.await;

	for key in phases {
		if !KEEP
			.iter()
			.any(|keep| key.starts_with(keep.as_bytes()))
		{
			global.remove(&key);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::{Held, mode_refusal};

	const STOPPED: Held = Held::Shadow { finished: false };
	const FINISHED: Held = Held::Shadow { finished: true };

	#[test]
	fn a_stopped_shadow_continues_as_a_shadow_or_a_delta_only() {
		assert_eq!(mode_refusal(STOPPED, true, false), None);
		assert_eq!(mode_refusal(STOPPED, false, true), None);
		let plain = mode_refusal(STOPPED, false, false).expect("a plain run is refused");
		assert!(plain.contains("stopped partway"), "{plain}");
	}

	#[test]
	fn a_finished_shadow_takes_only_a_delta() {
		assert_eq!(mode_refusal(FINISHED, false, true), None);
		assert!(mode_refusal(FINISHED, false, false).is_some());
		assert!(mode_refusal(FINISHED, true, false).is_some());
	}

	#[test]
	fn a_delta_needs_a_shadow_and_a_shadow_a_new_database() {
		assert!(mode_refusal(Held::Nothing, false, true).is_some());
		assert!(mode_refusal(Held::Plain, false, true).is_some());
		assert!(mode_refusal(Held::Plain, true, false).is_some());
		assert_eq!(mode_refusal(Held::Nothing, true, false), None);
		assert_eq!(mode_refusal(Held::Nothing, false, false), None);
		assert_eq!(mode_refusal(Held::Plain, false, false), None);
	}
}
