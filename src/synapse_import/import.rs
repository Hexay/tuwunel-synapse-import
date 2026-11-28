//! What to import from, and how.

use std::{fmt, path::PathBuf};

/// Rooms imported at once unless `--import-room-workers` says otherwise.
pub const DEFAULT_ROOM_WORKERS: usize = 4;

/// What to import from.
#[derive(Clone)]
pub struct Import {
	/// Synapse's `-c` paths: homeserver.yaml, then any further files or
	/// directories, merged as Synapse merges them.
	pub synapse_config: Vec<PathBuf>,

	/// Synapse's database: a SQLite file, or PostgreSQL as a libpq connection
	/// string or URL.
	pub synapse_db: String,

	/// The database Synapse's `databases:` moved its state groups to, if any.
	pub synapse_state_db: Option<String>,

	/// For a Synapse that delegated logins to MAS: MAS's database, like
	/// `synapse_db`, and its config.yaml. Both or neither.
	pub mas_db: Option<String>,
	pub mas_config: Option<PathBuf>,

	/// Continue an import that stopped partway.
	pub resume: bool,

	/// Imports into a throwaway database that is deleted afterwards; media is
	/// checked, not copied.
	pub dry_run: bool,

	/// Copy only media, while Synapse still runs; see `presync`.
	pub media_only: bool,

	/// Import while Synapse still runs, for `delta` to finish; see `shadow`.
	pub shadow: bool,

	/// At cutover, bring a shadow import up to date; see `shadow`.
	pub delta: bool,

	/// Rooms imported side by side.
	pub room_workers: usize,
}

/// Leaves out the connection strings, which may hold passwords.
impl fmt::Debug for Import {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		f.debug_struct("Import")
			.field("synapse_config", &self.synapse_config)
			.field("mas_config", &self.mas_config)
			.field("resume", &self.resume)
			.field("dry_run", &self.dry_run)
			.field("media_only", &self.media_only)
			.field("shadow", &self.shadow)
			.field("delta", &self.delta)
			.field("room_workers", &self.room_workers)
			.finish_non_exhaustive()
	}
}
