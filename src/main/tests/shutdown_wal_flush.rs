#![cfg(test)]

//! A write made while a plain cork is held reaches disk however the process
//! ends.
//!
//! RocksDB runs with `manual_wal_flush`, so a write made under any task's cork
//! sits in the process's WAL buffer until something flushes it. Each test
//! boots a child process that writes one row of `global` under a cork and then
//! leaves: one through the server's own shutdown with the cork still held (a
//! burst in flight at `server shutdown`), one by exiting right after the cork
//! drops (a kill after the burst). The parent then opens the database
//! read-only, replaying its WAL, and must find the row.

use std::{
	env::{current_exe, var},
	fs::remove_dir_all,
	mem::forget,
	path::{Path, PathBuf},
	process::{Command, exit},
};

use rust_rocksdb::{DB, Options};
use tuwunel::Args;
use tuwunel_core::{Result, err};
use tuwunel_service::Services;

use self::fixture::boot_at;

#[expect(
	dead_code,
	reason = "Only listener readiness is shared with the client API harness."
)]
mod client;
#[expect(dead_code)] // Each child boots its own database, so only `boot_at` is used.
mod fixture;

const CHILD_DATABASE_ENV: &str = "SHUTDOWN_WAL_FLUSH_TEST_DATABASE";
const CHILD_PHASE_ENV: &str = "SHUTDOWN_WAL_FLUSH_TEST_PHASE";
const KEY: &[u8] = b"shutdown_wal_flush_test";
const VALUE: &[u8] = b"written under a cork";

struct DatabasePath(PathBuf);

impl Drop for DatabasePath {
	fn drop(&mut self) { remove_dir_all(&self.0).ok(); }
}

#[test]
fn a_write_under_a_held_cork_survives_shutdown() -> Result { phase("held-cork", write_held) }

#[test]
fn a_write_under_a_dropped_cork_survives_exit() -> Result {
	phase("dropped-cork", write_then_exit)
}

/// The parent runs `name` in a child, then reads the row back.
///
/// The server parses the process's arguments, so the child gets none and runs
/// every test; each one but the phase's own returns at once.
fn phase<Exercise>(name: &str, exercise: Exercise) -> Result
where
	Exercise: AsyncFnOnce(&Services, &str) -> Result,
{
	match var(CHILD_PHASE_ENV) {
		| Ok(phase) if phase == name => {
			let database = var(CHILD_DATABASE_ENV).expect("the child's database is set");
			boot_at(Path::new(&database), &["fresh"], [], exercise)
		},
		| Ok(_) => Ok(()),
		| Err(_) => survives(name),
	}
}

#[expect(
	clippy::mem_forget,
	reason = "the cork must outlive the server's shutdown"
)]
async fn write_held(services: &Services, _: &str) -> Result {
	forget(services.db.cork());
	services.db["global"].insert(KEY, VALUE);

	Ok(())
}

#[expect(
	clippy::exit,
	reason = "the process must end without a shutdown"
)]
async fn write_then_exit(services: &Services, _: &str) -> Result {
	let cork = services.db.cork();
	services.db["global"].insert(KEY, VALUE);
	drop(cork);

	exit(0);
}

fn survives(name: &str) -> Result {
	let database = DatabasePath(Args::test_database_path(format!("shutdown-wal-flush-{name}")));
	let output = Command::new(current_exe()?)
		.env(CHILD_PHASE_ENV, name)
		.env(CHILD_DATABASE_ENV, &database.0)
		.output()?;

	assert!(
		output.status.success(),
		"{name} child failed with {}\nstderr:\n{}",
		output.status,
		String::from_utf8_lossy(&output.stderr),
	);

	let opts = Options::default();
	let columns = DB::list_cf(&opts, &database.0).map_err(|e| err!("list columns: {e}"))?;
	let db = DB::open_cf_for_read_only(&opts, &database.0, &columns, false)
		.map_err(|e| err!("open read-only: {e}"))?;

	let global = db
		.cf_handle("global")
		.ok_or_else(|| err!("column global missing"))?;

	let row = db
		.get_cf(&global, KEY)
		.map_err(|e| err!("read: {e}"))?;

	assert_eq!(row.as_deref(), Some(VALUE), "the corked write was lost");

	Ok(())
}
