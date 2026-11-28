//! `--import-synapse`: start the services without listening, import and/or
//! verify, then stop.
#![cfg(feature = "synapse_import")]

use std::{
	io::{ErrorKind, Write},
	path::Path,
	sync::Arc,
	time::Duration,
};

use tuwunel_core::{Err, Error, Result, err, warn};
use tuwunel_service::Services;
use tuwunel_synapse_import::{self as synapse_import, Import, Report, verify};

use crate::{Args, Runtime, Server, async_run, async_start, async_stop};

/// Writes the --translate-synapse-config the arguments ask for, if any, before
/// any tuwunel config or database is opened. Returns whether it ran.
pub fn translate_if_requested(args: &Args) -> Result<bool> {
	let Some(out) = &args.translate_synapse_config else {
		return Ok(false);
	};

	let config = synapse_import::translate_config(&args.import_synapse)?;
	if out.as_os_str() == "-" {
		std::io::stdout().write_all(config.as_bytes())?;
	} else {
		write_private(out, config.as_bytes())
			.map_err(|e| err!("Cannot write the translated config to {}: {e}", out.display()))?;
	}

	Ok(true)
}

/// Owner-only, an existing file included: the translation carries Synapse's
/// secrets (SMTP and TURN passwords, OIDC client secrets, the bcrypt pepper).
fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
	use std::{
		fs::{OpenOptions, Permissions},
		os::unix::fs::{OpenOptionsExt, PermissionsExt},
	};

	let mut file = OpenOptions::new()
		.write(true)
		.create(true)
		.truncate(false)
		.mode(0o600)
		.open(path)?;

	file.set_permissions(Permissions::from_mode(0o600))?;
	file.set_len(0)?;
	file.write_all(contents)
}

/// Runs the import the arguments ask for, if any. Returns whether one ran.
pub fn exec_if_requested(server: &Arc<Server>, runtime: &Runtime, args: &Args) -> Result<bool> {
	if args.import_synapse.is_empty() {
		return Ok(false);
	}

	let Some(synapse_db) = &args.synapse_db else {
		return Err!("--import-synapse needs --synapse-db");
	};

	let import = Import {
		synapse_config: args.import_synapse.clone(),
		synapse_db: synapse_db.clone(),
		synapse_state_db: args.synapse_state_db.clone(),
		mas_db: args.mas_db.clone(),
		mas_config: args.mas_config.clone(),
		resume: args.import_resume,
		dry_run: args.import_dry_run,
		media_only: args.import_media_only,
		shadow: args.import_shadow,
		delta: args.import_delta,
		room_workers: args.import_room_workers,
	};

	let options = verify::Options {
		sample: args.import_verify_sample,
		seed: args.import_verify_seed.clone(),
		rooms: None,
	};

	// args.rs points a dry run at its own database; a leftover one is stale.
	let database_path = &server.server.config.database_path;
	if args.import_dry_run {
		remove_dry_run_database(database_path)?;
	}

	// args.rs opens the database read-only for --import-verify-only and --import-rollback-report.
	let rollback_report = args.import_rollback_report.as_deref();
	let importing = !args.import_verify_only && rollback_report.is_none();
	let verifying = args.import_verify || args.import_verify_only;
	let outcome = runtime.block_on(async {
		let services = async_start(server).await?;
		let assessed = match rollback_report {
			| Some(_) => Some(synapse_import::rollback::rollback(&services, &import).await),
			| None => None,
		};

		let imported = match importing {
			| true => synapse_import::import(&services, &import)
				.await
				.map(Some),
			| false => Ok(None),
		};

		let verified = match (&imported, verifying) {
			| (Ok(report), true) => {
				let options = scoped(&options, report.as_ref(), args.import_verify_delta);
				Some(verify::verify(&services, &import, &options).await)
			},
			| _ => None,
		};

		// RocksDB isn't closed cleanly at shutdown (leaked Database references), so
		// unflushed memtables would make the first start replay the whole import.
		if importing && imported.is_ok() && !args.import_dry_run {
			services.db.engine.sort()?;
		}

		server.server.shutdown()?;
		drop(services);

		async_run(server).await?;
		async_stop(server).await?;

		Ok::<_, Error>((imported?, verified.transpose()?, assessed.transpose()?))
	});

	if args.import_dry_run {
		remove_dry_run_database(database_path)?;
	}

	let (report, verification, rollback) = outcome?;
	if let (Some(rollback), Some(path)) = (&rollback, rollback_report) {
		rollback.write(path)?;
	}

	if let (Some(report), Some(path)) = (&report, &args.import_report) {
		report.write_json(path)?;
	}

	if let Some(verification) = verification {
		if let Some(path) = &args.import_verify_report {
			verification.write(path)?;
		}

		if !verification.passed() {
			return Err!(
				"The import verification found {} mismatches",
				verification.mismatches_total
			);
		}
	}

	Ok(true)
}

/// Refuses to serve a database a Synapse import didn't finish, unless
/// --serve-unfinished-import allows it.
pub fn refuse_unfinished(services: &Services, allowed: bool) -> Result {
	match synapse_import::unfinished(services) {
		| Some(why) if !allowed =>
			Err!("Not serving: {why}. To serve it anyway, start with --serve-unfinished-import."),
		| Some(why) => {
			warn!("Serving an unfinished Synapse import (--serve-unfinished-import): {why}");
			Ok(())
		},
		| None => Ok(()),
	}
}

/// The verification limited to the delta's rooms, with --import-verify-delta.
fn scoped(options: &verify::Options, report: Option<&Report>, delta: bool) -> verify::Options {
	let rooms = report.filter(|_| delta).map(|report| {
		report
			.delta_room_ids
			.iter()
			.filter_map(|room_id| room_id.as_str().try_into().ok())
			.collect()
	});

	verify::Options { rooms, ..options.clone() }
}

fn remove_dry_run_database(path: &Path) -> Result {
	if path.extension() != Some("dry-run".as_ref()) {
		return Err!("Refusing to delete {}: not a dry-run database", path.display());
	}

	// RocksDB outlives shutdown (leaked Database references), and a background
	// flush can write files mid-delete; once its files are gone, it stops.
	let mut attempts = 0_u32;
	loop {
		match std::fs::remove_dir_all(path) {
			| Err(e) if e.kind() == ErrorKind::DirectoryNotEmpty && attempts < 20 => {
				attempts = attempts.saturating_add(1);
				std::thread::sleep(Duration::from_millis(100));
			},
			| Err(e) if e.kind() != ErrorKind::NotFound =>
				return Err!("Cannot delete the dry-run database {}: {e}", path.display()),
			| _ => return Ok(()),
		}
	}
}

#[cfg(test)]
mod tests {
	use std::{fs, os::unix::fs::PermissionsExt};

	use super::write_private;

	#[test]
	fn the_translation_is_owner_only_even_over_a_readable_file() {
		let path = std::env::temp_dir().join(format!("translate-{}.toml", std::process::id()));
		fs::write(&path, "old, longer contents").expect("a file");
		fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("permissions");

		write_private(&path, b"new").expect("written");
		let mode = fs::metadata(&path)
			.expect("metadata")
			.permissions()
			.mode();
		let contents = fs::read_to_string(&path).expect("readable");
		fs::remove_file(&path).expect("removed");

		assert_eq!(mode & 0o777, 0o600);
		assert_eq!(contents, "new");
	}
}
