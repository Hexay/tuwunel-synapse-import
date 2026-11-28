//! Synapse's per-file media flags that tuwunel has no column for, reported
//! with their counts. Quarantined files are skipped one by one in `media`.

use tuwunel_core::Result;
use tuwunel_service::Services;

use super::super::{Report, source::Source};

/// `authenticated` dates from Synapse 1.120 (schema 87); older rows predate it.
const TABLES: [&str; 2] = ["local_media_repository", "remote_media_cache"];

pub(in super::super) async fn report(
	services: &Services,
	source: &Source,
	report: &mut Report,
) -> Result {
	let protected = source
		.count_where("local_media_repository", "WHERE safe_from_quarantine")
		.await?;
	if protected > 0 {
		report.skip(format!(
			"{protected} media protected from quarantine (safe_from_quarantine): tuwunel has no \
			 quarantine, so there is nothing to protect them from"
		));
	}

	let mut authenticated: i64 = 0;
	for table in TABLES {
		if source.has_column(table, "authenticated").await? {
			let count = source
				.count_where(table, "WHERE authenticated")
				.await?;
			authenticated = authenticated.saturating_add(count);
		}
	}

	if authenticated > 0 && services.config.media.allow_legacy {
		report.skip(format!(
			"{authenticated} media Synapse served only over authenticated media: \
			 media.allow_legacy is on, so tuwunel also serves them without a login"
		));
	}

	Ok(())
}
