//! Debug builds only: lets fixtures/synapse/import-resume.sh stop an import at
//! an exact row, to kill it there. `SYNAPSE_IMPORT_FAILPOINT=<name>:<n>` parks
//! the import forever once the point `name` reports its `n`th row, and
//! `<name>:<n>:panic` panics there, to fail the import; release builds compile
//! every point to nothing. Not `TUWUNEL_`-prefixed, which tuwunel reads as
//! config.

/// Never returns when `name:count` is the configured failpoint.
#[cfg(debug_assertions)]
pub(super) async fn reached(name: &str, count: usize) {
	use std::sync::OnceLock;

	static TARGET: OnceLock<Option<String>> = OnceLock::new();

	let target = TARGET.get_or_init(|| std::env::var("SYNAPSE_IMPORT_FAILPOINT").ok());
	let point = format!("{name}:{count}");
	if let Some(target) = target
		&& target.strip_suffix(":panic") == Some(&point)
	{
		panic!("Synapse import failpoint {point} reached");
	}

	if let Some(target) = target
		&& *target == point
	{
		tuwunel_core::warn!(
			"Synapse import failpoint {name}:{count} reached, waiting to be killed"
		);
		std::future::pending::<()>().await;
	}
}

#[cfg(not(debug_assertions))]
#[inline]
pub(super) async fn reached(_name: &str, _count: usize) {}

/// Debug builds only: `SYNAPSE_IMPORT_DELTA_SLACK=<n>` stands in for a
/// delta window's slack (`shadow/window.rs`), so fixtures/synapse's
/// import-workers.sh can lag an events writer past it without 10,000 events.
#[cfg(debug_assertions)]
pub(super) fn delta_slack(slack: i64) -> i64 {
	std::env::var("SYNAPSE_IMPORT_DELTA_SLACK")
		.ok()
		.and_then(|slack| slack.parse().ok())
		.unwrap_or(slack)
}

#[cfg(not(debug_assertions))]
#[inline]
pub(super) fn delta_slack(slack: i64) -> i64 { slack }
