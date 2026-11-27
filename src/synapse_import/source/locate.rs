//! Which database `--synapse-db` names: a SQLite file (a path, or `sqlite:`
//! and a path) or PostgreSQL (a `postgresql://` URL or libpq `key=value`
//! pairs). Anything else is refused here, not by whichever driver it fell to.

use std::path::{Path, PathBuf};

use tuwunel_core::{Err, Result};

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Location {
	Sqlite(PathBuf),
	Postgres(String),
}

pub(super) fn locate(db: &str) -> Result<Location> {
	if let Some(path) = db
		.strip_prefix("sqlite://")
		.or_else(|| db.strip_prefix("sqlite:"))
	{
		return sqlite_file(Path::new(path)).map(Location::Sqlite);
	}

	if db.starts_with("postgresql://") || db.starts_with("postgres://") {
		return Ok(Location::Postgres(db.to_owned()));
	}

	let path = Path::new(db);
	if path.exists() {
		return sqlite_file(path).map(Location::Sqlite);
	}

	if db.contains('=') {
		return Ok(Location::Postgres(db.to_owned()));
	}

	// Not echoed unless it looks like a path: it may be a mistyped password.
	if db.contains('/')
		|| path
			.extension()
			.is_some_and(|ext| ext.eq_ignore_ascii_case("db"))
	{
		return Err!("No SQLite database at {db}: no such file");
	}

	Err!(
		"The Synapse database must be a SQLite file (a path, or sqlite:<path>), or a PostgreSQL \
		 postgresql:// URL or libpq key=value connection string"
	)
}

fn sqlite_file(path: &Path) -> Result<PathBuf> {
	match std::fs::metadata(path) {
		| Ok(metadata) if metadata.is_file() => Ok(path.to_path_buf()),
		| Ok(_) => Err!("{} is not a file, but a SQLite database is one", path.display()),
		| Err(e) => Err!("No SQLite database at {}: {e}", path.display()),
	}
}

#[cfg(test)]
mod tests {
	use super::{Location, locate};

	#[test]
	fn postgres_by_url_or_key_value() {
		for db in [
			"postgresql://synapse@localhost/synapse",
			"postgres://h/db",
			"host=/run dbname=s",
		] {
			assert_eq!(locate(db).expect("PostgreSQL"), Location::Postgres(db.into()));
		}
	}

	#[test]
	fn sqlite_by_path_or_scheme() {
		let file = std::env::temp_dir().join(format!("tuwunel-locate-{}.db", std::process::id()));
		std::fs::write(&file, b"").expect("a file");
		let path = file.to_str().expect("a UTF-8 path");

		let found = [path.to_owned(), format!("sqlite:{path}"), format!("sqlite://{path}")]
			.map(|db| locate(&db).expect("SQLite"));
		std::fs::remove_file(&file).ok();

		assert_eq!(found, [(); 3].map(|()| Location::Sqlite(file.clone())));
	}

	#[test]
	fn refuses_what_names_neither() {
		let missing = locate("/no/such/homeserver.db").expect_err("no file");
		assert!(
			missing
				.to_string()
				.contains("/no/such/homeserver.db"),
			"{missing}"
		);

		let scheme = locate("sqlite:/no/such.db").expect_err("no file");
		assert!(scheme.to_string().contains("No SQLite database"), "{scheme}");

		let dir =
			locate(&format!("sqlite:{}", std::env::temp_dir().display())).expect_err("a dir");
		assert!(dir.to_string().contains("not a file"), "{dir}");

		let neither = locate("hunter2").expect_err("neither");
		assert!(!neither.to_string().contains("hunter2"), "{neither}");
		assert!(
			neither
				.to_string()
				.contains("must be a SQLite file"),
			"{neither}"
		);
	}
}
