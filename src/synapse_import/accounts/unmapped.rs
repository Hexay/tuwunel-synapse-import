//! Account columns tuwunel has no place for, reported with a count per value
//! rather than a line per user.

use tuwunel_core::Result;

use super::super::{Report, source::Source};

pub(super) async fn report(source: &Source, report: &mut Report) -> Result {
	let types = source
		.rows(
			"SELECT user_type, count(*) FROM users WHERE user_type IS NOT NULL GROUP BY user_type \
			 ORDER BY user_type",
			&[],
		)
		.await?;

	for row in types {
		let (user_type, count): (String, i64) = (row.get(0), row.get(1));
		report.skip(format!(
			"{count} users of Synapse user_type {user_type:?}: tuwunel has no user types, so they \
			 import as ordinary users"
		));
	}

	let consented = source
		.count_where("users", "WHERE consent_version IS NOT NULL")
		.await?;
	if consented > 0 {
		report.skip(format!(
			"{consented} users' acceptance of the privacy policy (consent_version): tuwunel keeps \
			 no record of it, and its registration_terms ask only at registration"
		));
	}

	Ok(())
}
