//! Debug builds only: `SYNAPSE_IMPORT_APPSERVICE_DELAY_MS=<ms>` holds the
//! registrations' load back, so the Synapse importer's verify meets them
//! unloaded, as a resumed import that skips its appservices phase can
//! (fixtures/synapse/import-resume.sh). Release builds compile it to nothing.
//! Not `TUWUNEL_`-prefixed, which tuwunel reads as config.

#[cfg(debug_assertions)]
pub(super) async fn delay_load_failpoint() {
	let Some(ms) = std::env::var("SYNAPSE_IMPORT_APPSERVICE_DELAY_MS")
		.ok()
		.and_then(|ms| ms.parse().ok())
	else {
		return;
	};

	tuwunel_core::warn!("Appservice registrations load in {ms} ms: failpoint");
	tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
}

#[cfg(not(debug_assertions))]
#[inline]
pub(super) async fn delay_load_failpoint() {}
