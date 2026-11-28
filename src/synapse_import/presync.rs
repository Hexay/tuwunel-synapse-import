//! `--import-media-only`: copies the media store into the new database while
//! Synapse still runs, so the import at cutover copies only files added since.
//!
//! Synapse never rewrites a stored file, so a file already here at its full
//! length is skipped (`media::store`). Media Synapse quarantined or deleted
//! after the pre-sync are removed again by the cutover's media phase.

use std::collections::HashSet;

use ruma::Mxc;
use tuwunel_core::{Err, Result, info};
use tuwunel_service::Services;

use super::{
	FINISHED_MARKER, Report, STARTED_MARKER, config::SynapseConfig, marker_present, media,
	preflight, remote_media, source::Source, stamp,
};

const MARKER: &str = "synapse_import_media_presync";

pub(super) async fn media(
	services: &Services,
	config: &SynapseConfig,
	source: &Source,
) -> Result<Report> {
	if marker_present(services, STARTED_MARKER) || marker_present(services, FINISHED_MARKER) {
		return Err!("The media pre-sync must run before the import, into its new database");
	}

	preflight::check_identity_only(services, config)?;
	mark(services);

	let mut report = Report::default();
	let store = &config.media_store_path;
	info!("Pre-syncing media");
	media::import(services, source, store, false, &mut report).await?;
	remote_media::import(services, source, store, false, &mut report).await?;
	report.log();
	Ok(report)
}

pub(super) fn happened(services: &Services) -> bool { marker_present(services, MARKER) }

/// A shadow import's media phases are a pre-sync too.
pub(super) fn mark(services: &Services) { stamp(services, MARKER); }

/// Removes local media a pre-sync copied that Synapse no longer lists.
pub(super) async fn remove_unlisted(
	services: &Services,
	listed: &HashSet<String>,
	report: &mut Report,
) -> Result {
	let ours = services.globals.server_name();
	let stored: HashSet<_> = services
		.media
		.get_all_mxcs()
		.await?
		.into_iter()
		.collect();

	for mxc in stored {
		let Ok(parts) = mxc.parts() else {
			continue;
		};

		if parts.server_name != ours || listed.contains(parts.media_id) {
			continue;
		}

		services.media.delete(&parts).await?;
		report.skip(format!("media {mxc}: deleted in Synapse after the pre-sync, so removed"));
	}

	Ok(())
}

/// Removes a pre-synced copy of media Synapse has since quarantined.
pub(super) async fn remove_quarantined(services: &Services, mxc: &Mxc<'_>) -> Result {
	if services.media.get_metadata(mxc).await.is_some() {
		services.media.delete(mxc).await?;
	}

	Ok(())
}
