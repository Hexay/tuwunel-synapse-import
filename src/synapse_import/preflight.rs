//! Refuses an import that cannot be lossless, before anything is written.
//!
//! Each check gathers its facts from the services and databases, then hands
//! them to a pure `*_problem` function that words the refusal, so every
//! refusal is unit-tested without a server (see `preflight/tests.rs`).

mod media;
mod old_keys;
mod problems;

use std::ops::RangeInclusive;

use tuwunel_core::{Err, Result, info, warn};
use tuwunel_service::Services;

use self::problems::{
	auth_problem, partial_state_problem, schema_problem, server_name_problem,
	signing_key_problem, target_problems, unfinished_problem,
};
use super::{config::SynapseConfig, mas::Mas, source::Source};

/// Synapse 1.100 through 1.164, the releases this import is tested against
/// (1.165 shares 1.164's schema 95). Columns added in between are checked by
/// name (`Source::column_or`), not by this number.
const SUPPORTED_SCHEMA: RangeInclusive<i32> = 84..=95;

/// Tables that must be empty: work Synapse accepted but hadn't finished.
const MUST_BE_EMPTY: [(&str, &str); 2] = [
	(
		"federation_inbound_events_staging",
		"incoming federation events are still queued",
	),
	("background_updates", "Synapse's own database updates haven't finished"),
];

/// Lists every problem at once rather than stopping at the first, and
/// returns the warnings. A dry run or a shadow import (`live_ok`) may read a
/// running Synapse: its read-only snapshot is consistent, so what only a live
/// server causes warns there instead of refusing. A `delta` skips the warnings
/// its shadow import already gave that cost a scan of every event.
pub(super) async fn check(
	services: &Services,
	config: &SynapseConfig,
	source: &Source,
	mas: Option<&Mas>,
	resuming: bool,
	live_ok: bool,
	delta: bool,
) -> Result<Vec<String>> {
	let audit = config.audit(source.has_state_db());
	let (mut problems, mut warnings) = (audit.refusals, audit.warnings);
	let providers = audit.storage_providers;
	let mut live_found = Vec::new();
	let mut problem = |p: String| problems.push(p);
	let mut live = |p: String| live_found.push(p);

	check_identity(services, config, &mut problem);
	check_auth(services, config, mas, &mut problem, &mut live).await?;
	let schema = check_source(source, &mut problem, &mut live).await?;
	check_target(services, source, resuming, &mut problem).await?;
	let server_name = services.globals.server_name().as_str();
	warnings.extend(old_keys::expiry_warnings(source, config, server_name, delta).await?);
	match media::check(services, config, source, providers.as_deref()).await? {
		| Some(Ok(warning)) => warnings.push(warning),
		| Some(Err(refusal)) => problem(refusal),
		| None => {},
	}

	match live_ok {
		| true => warnings.extend(
			live_found
				.iter()
				.map(String::as_str)
				.map(live_warning),
		),
		| false => problems.extend(live_found),
	}

	for warning in &warnings {
		warn!("Synapse import: {warning}");
	}

	if !problems.is_empty() {
		return Err!("Cannot import from Synapse:\n- {}", problems.join("\n- "));
	}

	let server_name = services.globals.server_name();
	info!("Preflight passed: Synapse schema {schema}, server {server_name}");
	Ok(warnings)
}

fn live_warning(problem: &str) -> String {
	format!(
		"{problem} (only a warning in a dry run or a shadow import, which read a consistent \
		 snapshot)"
	)
}

/// The media pre-sync's only check: media are stored under the server's name.
pub(super) fn check_identity_only(services: &Services, config: &SynapseConfig) -> Result {
	let mut problems = Vec::new();
	check_identity(services, config, &mut |p| problems.push(p));
	if !problems.is_empty() {
		return Err!("Cannot pre-sync media from Synapse:\n- {}", problems.join("\n- "));
	}

	Ok(())
}

/// The same server name and signing key, so other servers see the same server.
fn check_identity(services: &Services, config: &SynapseConfig, problem: &mut impl FnMut(String)) {
	let ours = services.globals.server_name().as_str();
	server_name_problem(config.server_name.as_str(), ours)
		.into_iter()
		.chain(signing_key_problem(&config.signing_key_path, services.server_keys.keypair()))
		.for_each(problem);
}

/// What users log in with: Synapse's password hashes, or MAS's whole database.
async fn check_auth(
	services: &Services,
	config: &SynapseConfig,
	mas: Option<&Mas>,
	problem: &mut impl FnMut(String),
	live: &mut impl FnMut(String),
) -> Result {
	let pepper = config.password_config.pepper.as_deref();
	let ours = services
		.config
		.authentication
		.imported_bcrypt_pepper
		.as_deref();
	if let Some(p) = auth_problem(config.delegates_auth(), mas.is_some(), ours, pepper) {
		problem(p);
	}

	if let Some(mas) = mas.filter(|_| config.delegates_auth()) {
		mas.check(services, problem).await?;
		if let Some(clients) = mas.source.other_clients().await? {
			live(format!("MAS's database is still in use ({clients}); stop MAS first"));
		}
	}

	Ok(())
}

/// A supported, idle Synapse database; returns its schema version.
async fn check_source(
	source: &Source,
	problem: &mut impl FnMut(String),
	live: &mut impl FnMut(String),
) -> Result<i32> {
	if !source.has_table("schema_version").await? {
		return Err!("--synapse-db is not a Synapse database: it has no schema_version table");
	}

	let schema: i32 = source
		.rows("SELECT version FROM schema_version", &[])
		.await?
		.first()
		.map_or(0, |row| row.get(0));

	problem_if(schema_problem(schema), problem);

	let state = source
		.has_state_db()
		.then(|| ("state ", source.state()));

	for (db, source) in std::iter::once(("", source)).chain(state) {
		if let Some(clients) = source.other_clients().await? {
			live(format!(
				"Synapse's {db}database is still in use ({clients}); stop Synapse and its \
				 workers first, or both servers will accept messages the other never sees"
			));
		}
	}

	if source.has_state_db() && !source.state().has_table("state_groups").await? {
		problem("--synapse-state-db has no state_groups table".into());
	}

	for (table, why) in MUST_BE_EMPTY {
		problem_if(unfinished_problem(table, why, source.count(table).await?), live);
	}

	let partial: Vec<String> = source
		.rows("SELECT room_id FROM partial_state_rooms ORDER BY room_id", &[])
		.await?
		.iter()
		.map(|row| row.get(0))
		.collect();

	problem_if(partial_state_problem(&partial), problem);
	Ok(schema)
}

/// A new tuwunel database, whose server user no Synapse user would merge into.
async fn check_target(
	services: &Services,
	source: &Source,
	resuming: bool,
	problem: &mut impl FnMut(String),
) -> Result {
	let server_user = services.globals.server_user.as_str();
	let taken = !source
		.rows("SELECT 1 FROM users WHERE name = $1", &[&server_user])
		.await?
		.is_empty();

	let users = services.users.count().await;
	target_problems(server_user, taken, resuming, users)
		.into_iter()
		.for_each(problem);

	Ok(())
}

fn problem_if(found: Option<String>, problem: &mut impl FnMut(String)) {
	if let Some(p) = found {
		problem(p);
	}
}

#[cfg(test)]
mod tests;
