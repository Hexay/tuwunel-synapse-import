//! Files the import writes for the operator: they carry Synapse's secrets
//! (the translated config) or users' personal data (reports name email
//! addresses and push keys), so only their owner may read them.

use std::{
	fs::{OpenOptions, Permissions},
	io::Write,
	os::unix::fs::{OpenOptionsExt, PermissionsExt},
	path::Path,
};

/// Owner-only, an existing file included.
pub fn write_private(path: &Path, contents: &[u8]) -> std::io::Result<()> {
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

#[cfg(test)]
mod tests {
	use std::{
		fs,
		os::unix::fs::PermissionsExt,
		path::{Path, PathBuf},
	};

	use super::write_private;
	use crate::{Report, rollback::Rollback, verify::Verification};

	/// A file there already, readable by anyone.
	fn readable(stem: &str, extension: &str) -> PathBuf {
		let name = format!("{stem}-{}.{extension}", std::process::id());
		let path = std::env::temp_dir().join(name);
		fs::write(&path, "old, longer contents").expect("a file");
		fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).expect("permissions");
		path
	}

	fn mode(path: &Path) -> u32 {
		let mode = fs::metadata(path)
			.expect("metadata")
			.permissions()
			.mode();
		fs::remove_file(path).expect("removed");
		mode & 0o777
	}

	#[test]
	fn written_owner_only_even_over_a_readable_file() {
		let path = readable("private", "json");
		write_private(&path, b"new").expect("written");
		assert_eq!(fs::read_to_string(&path).expect("readable"), "new");
		assert_eq!(mode(&path), 0o600);
	}

	#[test]
	fn every_report_is_owner_only() {
		let (json, txt) = (readable("verify", "json"), readable("verify", "txt"));
		Verification::default()
			.write(&json)
			.expect("written");
		assert_eq!((mode(&json), mode(&txt)), (0o600, 0o600), "the verification");

		let (json, sql) = (readable("rollback", "json"), readable("rollback", "sql"));
		Rollback::default().write(&json).expect("written");
		assert_eq!((mode(&json), mode(&sql)), (0o600, 0o600), "the rollback report");

		let json = readable("report", "json");
		Report::default()
			.write_json(&json)
			.expect("written");
		assert_eq!(mode(&json), 0o600, "the import report");
	}
}
