//! A small SQLite database for tests, as the PostgreSQL backend needs a server.

use std::path::PathBuf;

use super::Source;

/// A database file that is removed again when dropped.
pub(crate) struct TempDb(PathBuf);

impl TempDb {
	pub(crate) fn new(name: &str, sql: &str) -> Self {
		let path = std::env::temp_dir()
			.join(format!("tuwunel-synapse-import-{name}-{}.db", std::process::id()));
		std::fs::remove_file(&path).ok();

		let connection = rusqlite::Connection::open(&path).expect("a new database");
		connection
			.execute_batch(sql)
			.expect("the test schema");
		drop(connection);

		Self(path)
	}

	pub(crate) fn url(&self) -> &str { self.0.to_str().expect("a UTF-8 path") }

	pub(crate) async fn source(&self) -> Source {
		Source::connect(self.url())
			.await
			.unwrap_or_else(|e| panic!("opens: {e}"))
	}
}

impl Drop for TempDb {
	fn drop(&mut self) { std::fs::remove_file(&self.0).ok(); }
}
