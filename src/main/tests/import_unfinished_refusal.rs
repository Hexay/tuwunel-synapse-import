//! A start refused for an unfinished Synapse import runs no service first.
//!
//! The seed clears a migration's stamp, which any start that reaches the
//! migrations writes back, and leaves a startup wake the sender would take.
//! The check boots without migrations. Each boot is a child process, since a
//! stopped server keeps the database lock until it exits.

#![cfg(test)]
#![cfg(feature = "synapse_import")]

use std::{
	env::{current_exe, var},
	fs::remove_dir_all,
	path::{Path, PathBuf},
	process::Command,
};

use tuwunel::{Args, Runtime, Server, async_exec, async_run, async_start, async_stop};
use tuwunel_core::{Err, Result, ruma::server_name};
use tuwunel_service::Services;

const DATABASE_ENV: &str = "IMPORT_REFUSAL_TEST_DATABASE";
const PHASE_ENV: &str = "IMPORT_REFUSAL_TEST_PHASE";
const SHADOW_WATERMARK: &[u8] = b"synapse_import_shadow_watermark";
const MIGRATION_STAMP: &[u8] = b"rebuild_live_thread_activity";
const WAKE: &[u8] = b"sending_startup_wake\xFFpeer.invalid";

#[test]
fn a_refused_start_runs_no_migration_or_sender() -> Result {
	if let Ok(phase) = var(PHASE_ENV) {
		let database = PathBuf::from(var(DATABASE_ENV).expect("the child's database is set"));

		return match phase.as_str() {
			| "seed" => maintenance_boot(&database, &["fresh"], &[], seed),
			| "refused" => refused_start(&database),
			| "check" =>
				maintenance_boot(&database, &[], &["database_migrations=false"], untouched),
			| _ => Err!("unknown import refusal child phase: {phase}"),
		};
	}

	let database = Args::test_database_path("import-unfinished-refusal");
	let outcome = ["seed", "refused", "check"]
		.iter()
		.try_for_each(|phase| run_child(&database, phase));

	remove_dir_all(&database).ok();
	outcome
}

async fn seed(services: &Services) -> Result {
	let global = &services.db["global"];
	global.insert(SHADOW_WATERMARK, b"{}");
	global.remove(MIGRATION_STAMP);
	services
		.sending
		.wake_at_next_start(server_name!("peer.invalid"));

	Ok(())
}

async fn untouched(services: &Services) -> Result {
	let global = &services.db["global"];
	if global.get(MIGRATION_STAMP).await.is_ok() {
		return Err!("the refused start ran the migrations");
	}

	match global.get(WAKE).await {
		| Ok(_) => Ok(()),
		| Err(_) => Err!("the refused start took the import's startup wake"),
	}
}

/// A plain start, which senders would federate from.
fn refused_start(database: &Path) -> Result {
	let args = Args::default_test(&[])
		.with_database_path(database)
		.with_option("listening=false")
		.with_option("logging.enable=false");

	let runtime = Runtime::new(Some(&args))?;
	let server = Server::new(Some(&args), Some(&runtime))?;
	let outcome = runtime.block_on(async_exec(&server));
	drop(server);
	drop(runtime);

	match outcome {
		| Err(error) if error.to_string().contains("Not serving") => Ok(()),
		| other => Err!("the shadow database's start wasn't refused: {other:?}"),
	}
}

fn maintenance_boot<F>(
	database: &Path,
	harnesses: &[&str],
	options: &[&str],
	exercise: F,
) -> Result
where
	F: AsyncFnOnce(&Services) -> Result,
{
	let args = options.iter().fold(
		Args::default_test(harnesses)
			.with_maintenance()
			.with_database_path(database)
			.with_option("logging.enable=false"),
		|args, option| args.with_option(*option),
	);

	let runtime = Runtime::new(Some(&args))?;
	let server = Server::new(Some(&args), Some(&runtime))?;
	let outcome = runtime.block_on(async {
		let services = async_start(&server).await?;
		let outcome = exercise(&services).await;
		drop(services);
		server.server.shutdown()?;
		async_run(&server).await?;
		async_stop(&server).await?;

		outcome
	});

	drop(server);
	drop(runtime);
	outcome
}

fn run_child(database: &Path, phase: &str) -> Result {
	let output = Command::new(current_exe()?)
		.env(DATABASE_ENV, database)
		.env(PHASE_ENV, phase)
		.output()?;

	if !output.status.success() {
		let stdout = String::from_utf8_lossy(&output.stdout);
		let stderr = String::from_utf8_lossy(&output.stderr);

		return Err!("the {phase} child failed: {}\n{stdout}\n{stderr}", output.status);
	}

	Ok(())
}
