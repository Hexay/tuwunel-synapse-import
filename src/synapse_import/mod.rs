//! One-shot import of a stopped Synapse server into a new tuwunel database,
//! behind `tuwunel --import-synapse`. The operator's guide is
//! docs/deploying/migrating-from-synapse.md.
//!
//! [`import`] runs the preflight checks, which refuse before anything is
//! written, then these phases in order, each relying only on earlier ones:
//!
//! 1. identity: Synapse's old signing keys, its cache of other servers' keys
//! 2. accounts: users, password hashes, admin rights, moderation, profiles
//! 3. threepids: email bindings
//! 4. sso: single sign-on links
//! 5. oauth_clients: MAS's OAuth clients (MAS only)
//! 6. appservices: registrations
//! 7. sessions: devices, their access and refresh tokens, dehydrated devices
//! 8. crypto: cross-signing, device, one-time and fallback keys; Synapse's
//!    cache of remote users' cross-signing keys, which our users signed
//! 9. backups: server-side key backups
//! 10. inbox: undelivered to-device messages
//! 11. rooms: events (not those Synapse rejected), state, invites and knocks in
//!     rooms we aren't in, aliases, the public room directory, forgotten rooms
//! 12. receipts
//! 13. notifications: unread counts and the `/notifications` list
//! 14. media: the local media store
//! 15. remote_media: Synapse's cache of other servers' media
//! 16. userdata: account data, tags, filters
//! 17. presence: last presence and status messages
//! 18. device_lists: every room's members marked as having changed devices;
//!     peers handed over (see `device_lists.rs`)
//! 19. outbox: what Synapse hadn't sent appservices and other servers' devices
//! 20. push_rules
//! 21. admin: blocked rooms, registration tokens
//! 22. delayed_events: pending ones, under their own `delay_id`
//! 23. leftovers: counts what tuwunel has no place for
//! 24. pushers: last, so nothing imported earlier triggers a push
//!
//! The import is resumable at phase granularity: each phase is stamped done in
//! the `global` column family once it completes. A rerun with
//! `--import-resume` skips stamped phases and reruns the first unfinished one
//! from its start, so every phase must be idempotent, re-applying whatever an
//! interrupted run already wrote rather than skipping it. A shadow import and
//! its delta at cutover rely on that too (`shadow.rs`).
//!
//! A malformed row is skipped and named in the [`Report`]; only a failing
//! database or service stops the import.
//!
//! [`verify::verify`] then proves an import against Synapse's database.

mod accounts;
mod admin;
mod appservices;
mod backups;
mod config;
mod crypto;
mod delayed_events;
mod device_lists;
mod failpoint;
#[cfg(any(feature = "fuzzing", test))]
#[doc(hidden)]
pub mod fuzz;
mod identity;
mod import;
mod inbox;
mod leftovers;
mod mas;
mod media;
mod notifications;
mod old_keys;
mod outbox;
mod preflight;
mod presence;
mod presync;
mod private_file;
mod push_rules;
mod pushers;
mod receipts;
mod remote_media;
mod report;
pub mod rollback;
mod rooms;
mod sessions;
mod shadow;
mod skipped;
mod source;
mod sso;
mod threepids;
mod userdata;
pub mod verify;

use std::path::PathBuf;

use tuwunel_core::{Err, Result, info};
use tuwunel_service::Services;

use self::{config::SynapseConfig, mas::Mas, source::Source};
pub use self::{
	import::{DEFAULT_ROOM_WORKERS, Import},
	private_file::write_private,
	report::Report,
};

const STARTED_MARKER: &str = "synapse_import";
const FINISHED_MARKER: &str = "synapse_import_finished";
/// The notification list is indexed by room (`pusher::index_notifications`):
/// from the start of a new shadow import, or by a later shadow run or delta
/// over an older binary's. A plain import never writes it.
const INDEXED_MARKER: &str = "synapse_import_notifications_indexed";

/// Runs a phase unless an earlier run already stamped it done.
macro_rules! phase {
	($services:expr, $marker:literal, $run:expr) => {
		if !marker_present($services, $marker) {
			info!("Importing {}", $marker.trim_start_matches("synapse_import_"));
			// Boxed, or every phase's future is inlined into import's stack frame.
			Box::pin($run).await?;
			stamp($services, $marker);
		}
	};
}

/// Imports a stopped Synapse server into this server's new database.
pub async fn import(services: &Services, import: &Import) -> Result<Report> {
	let config = SynapseConfig::read(&import.synapse_config)?;
	let source = Source::synapse(&import.synapse_db, import.synapse_state_db.as_deref()).await?;
	if import.media_only {
		return presync::media(services, &config, &source).await;
	}

	let mas = Mas::connect(import).await?;
	let mas = mas.as_ref();
	if marker_present(services, FINISHED_MARKER) {
		return Err!("This database already holds a finished Synapse import");
	}

	shadow::check_mode(services, import)?;
	shadow::check_source(&source, import).await?;
	let resuming = marker_present(services, STARTED_MARKER);
	if resuming && !import.resume && !import.delta {
		return Err!(
			"An import into this database stopped partway; run again with --import-resume to \
			 continue it"
		);
	}

	// A shadow reads a live Synapse, from one consistent snapshot as a dry run does; not SQLite's.
	let live_ok = import.dry_run || import.shadow;
	let mut warnings =
		preflight::check(services, &config, &source, mas, resuming, live_ok).await?;
	warnings.extend(old_keys::scan_or_reuse(services, &source, &config, import.delta).await?);
	stamp(services, STARTED_MARKER);
	if !resuming && import.shadow {
		stamp(services, INDEXED_MARKER);
	}

	let mut report = Report {
		dry_run: import.dry_run,
		resumed: resuming && !import.delta,
		shadow: import.shadow,
		delta: import.delta,
		warnings,
		..Report::default()
	};
	let r = &mut report;

	if import.shadow {
		shadow::record(services, &source).await?;
		presync::mark(services);
	}

	let window = match import.delta {
		| true => Some(shadow::prepare(services, &source, r).await?),
		| false => None,
	};

	phase!(
		services,
		"synapse_import_identity",
		identity::import(services, &config, &source, r)
	);
	phase!(
		services,
		"synapse_import_accounts",
		accounts::import(services, &config, &source, mas, r)
	);
	phase!(
		services,
		"synapse_import_threepids",
		threepids::import(services, &source, mas, r)
	);
	phase!(services, "synapse_import_sso", sso::import(services, &config, &source, mas, r));
	if let Some(mas) = mas {
		phase!(services, "synapse_import_oauth_clients", mas::clients::import(services, mas, r));
	}
	phase!(
		services,
		"synapse_import_appservices",
		appservices::import(services, &config, r)
	);
	phase!(services, "synapse_import_sessions", sessions::import(services, &source, mas, r));
	phase!(services, "synapse_import_crypto", crypto::import(services, &source, r));
	phase!(services, "synapse_import_backups", backups::import(services, &source, r));
	phase!(services, "synapse_import_inbox", inbox::import(services, &source, r));
	phase!(
		services,
		"synapse_import_rooms",
		rooms::import(services, &source, import.room_workers, window.as_ref(), r)
	);
	phase!(services, "synapse_import_receipts", receipts::import(services, &source, r));
	phase!(
		services,
		"synapse_import_notifications",
		notifications::import(services, &source, r)
	);
	phase!(
		services,
		"synapse_import_media",
		media::import(services, &source, &config.media_store_path, import.dry_run, r)
	);
	phase!(
		services,
		"synapse_import_remote_media",
		remote_media::import(services, &source, &config.media_store_path, import.dry_run, r)
	);
	phase!(services, "synapse_import_userdata", userdata::import(services, &source, r));
	phase!(services, "synapse_import_presence", presence::import(services, &source, r));
	phase!(services, "synapse_import_device_lists", device_lists::import(services));
	phase!(services, "synapse_import_outbox", outbox::import(services, &source, r));
	phase!(services, "synapse_import_push_rules", push_rules::import(services, &source, r));
	phase!(services, "synapse_import_admin", admin::import(services, &config, &source, r));
	phase!(
		services,
		"synapse_import_delayed_events",
		delayed_events::import(services, &source, r)
	);
	phase!(services, "synapse_import_leftovers", leftovers::report(&source, mas, r));
	phase!(services, "synapse_import_pushers", pushers::import(services, &source, r));

	report.skipped.extend(source.take_malformed());
	if import.delta {
		report.delta_room_ids = shadow::delta_rooms(services).await;
	}

	match import.shadow {
		| true => shadow::finish_shadow(services),
		| false => stamp(services, FINISHED_MARKER),
	}

	report.log();
	Ok(report)
}

/// `--translate-synapse-config`: a tuwunel config from Synapse's, with what
/// the import would refuse or warn about at its top.
pub fn translate_config(synapse_config: &[PathBuf]) -> Result<String> {
	SynapseConfig::read(synapse_config).map(|config| config.translate())
}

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

fn marker_present(services: &Services, marker: &str) -> bool {
	services.db["global"]
		.get_blocking(marker.as_bytes())
		.is_ok()
}

fn stamp(services: &Services, marker: &str) {
	services.db["global"].insert(marker.as_bytes(), []);
}
