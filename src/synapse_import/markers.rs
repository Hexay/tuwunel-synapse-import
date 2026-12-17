//! What an import has done, stamped in the `global` column family, and so
//! whether the database may be served.

use tuwunel_service::Services;

use super::{presync, shadow};

pub(super) const STARTED_MARKER: &str = "synapse_import";
pub(super) const FINISHED_MARKER: &str = "synapse_import_finished";
/// The notification list is indexed by room (`pusher::index_notifications`):
/// from the start of a new shadow import, or by a later shadow run or delta
/// over an older binary's. A plain import never writes it.
pub(super) const INDEXED_MARKER: &str = "synapse_import_notifications_indexed";

/// Why this database mustn't be served yet, if an import didn't finish.
///
/// A shadow import's Synapse may still be serving, so tuwunel would answer
/// for the same server name from a stale copy.
#[must_use]
pub fn unfinished(services: &Services) -> Option<&'static str> {
	if marker_present(services, FINISHED_MARKER) {
		None
	} else if shadow::present(services) {
		Some(
			"This database holds a shadow import of a Synapse that may still be serving: stop \
			 Synapse and run --import-delta before serving it",
		)
	} else if marker_present(services, STARTED_MARKER) {
		Some("An import into this database stopped partway: finish it with --import-resume")
	} else if presync::happened(services) {
		Some("This database holds only a media pre-sync: run the import into it first")
	} else {
		None
	}
}

pub(super) fn marker_present(services: &Services, marker: &str) -> bool {
	services.db["global"]
		.get_blocking(marker.as_bytes())
		.is_ok()
}

pub(super) fn stamp(services: &Services, marker: &str) {
	services.db["global"].insert(marker.as_bytes(), []);
}
