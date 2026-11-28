//! `--import-shadow` imports a running Synapse from one consistent snapshot
//! and records where its streams stood; `--import-delta`, with Synapse
//! stopped, brings that database up to date at cutover.
//!
//! The delta reruns every phase. Rooms take only the events tuwunel doesn't
//! hold yet (`window`); every other phase is idempotent and re-applied whole,
//! after `prune` removes what Synapse deleted since. What a delta can't carry
//! over refuses it before anything is written (`refusals`). The design and its
//! limits: migrator research/lanes/r3-shadow.md.

mod prune;
mod refusals;
mod window;

use std::collections::BTreeSet;

use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tuwunel_core::{Err, Result, err, info};
use tuwunel_service::Services;

pub(super) use self::window::{Since, Window, held};
use super::{Import, Report, marker_present, source::Source, stamp};

/// Stamped in place of the finished marker once a shadow import completes.
const SHADOW_MARKER: &str = "synapse_import_shadow";
const WATERMARK: &str = "synapse_import_shadow_watermark";
const PREPARED_MARKER: &str = "synapse_import_delta_prepared";

/// Where Synapse's streams stood in the shadow's snapshot.
#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Watermark {
	pub(super) events_max: i64,
	pub(super) events_min: i64,

	/// Outliers Synapse later moved into a timeline are numbered in this
	/// stream, not by their event's position.
	pub(super) ex_outlier_max: i64,

	pub(super) erased: BTreeSet<String>,

	/// (user, room) pairs with tags: tuwunel also copies tags into an
	/// upgraded room itself, which a delta must leave alone.
	pub(super) tagged: BTreeSet<(String, String)>,
}

pub(super) fn shadowed(services: &Services) -> bool { marker_present(services, SHADOW_MARKER) }

/// Refuses a combination of database and flags the shadow workflow doesn't
/// allow, before anything is read from Synapse.
pub(super) fn check_mode(services: &Services, import: &Import) -> Result {
	match (shadowed(services), import.delta) {
		| (false, true) => Err!(
			"--import-delta brings an --import-shadow database up to date; this database holds \
			 no shadow import"
		),
		| (true, false) => Err!(
			"This database holds a shadow import: stop Synapse, then run --import-delta to \
			 finish it"
		),
		| _ => Ok(()),
	}
}

/// Records the snapshot's stream positions, once: a resumed shadow keeps the
/// first run's, the oldest its phases may have read.
pub(super) async fn record(services: &Services, source: &Source) -> Result {
	if services.db["global"]
		.get_blocking(WATERMARK.as_bytes())
		.is_ok()
	{
		return Ok(());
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
		ex_outlier_max: ex_outlier.first().map_or(0, |row| row.get(0)),
		erased: erased_users(source).await?,
		tagged: tagged_rooms(source).await?,
	};

	info!(?watermark, "Shadow import: recorded Synapse's stream positions");
	let json = serde_json::to_vec(&watermark)?;
	services.db["global"].insert(WATERMARK.as_bytes(), json);
	Ok(())
}

pub(super) fn finish_shadow(services: &Services) { stamp(services, SHADOW_MARKER); }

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

/// Every `synapse_import_<phase>` marker; rooms, the shadow's own and the
/// media pre-sync's are kept.
async fn clear_phase_markers(services: &Services) {
	const KEEP: [&str; 4] = [
		"synapse_import_room:",
		"synapse_import_shadow",
		"synapse_import_delta",
		"synapse_import_media_presync",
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
