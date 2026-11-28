//! Synapse's secrets other local users can read: whoever reads the signing
//! key can sign as this server, and homeserver.yaml holds the database
//! password and the shared secrets. Warnings only: tuwunel reads them as is.

use std::path::{Path, PathBuf};

pub(super) fn warnings(signing_key: &Path, configs: &[PathBuf]) -> Vec<String> {
	let key = readable(signing_key, 0o044).map(|mode| {
		format!(
			"{} is readable by group or others (mode {mode:o}): whoever can read \
			 it can sign as this server. chmod 600 it, and the copy tuwunel's signing_key_path \
			 names",
			signing_key.display()
		)
	});

	let configs = configs.iter().filter_map(|path| {
		readable(path, 0o004).map(|mode| {
			format!(
				"{} is readable by every local user (mode {mode:o}) and may hold the database \
				 password and shared secrets; chmod o-r it",
				path.display()
			)
		})
	});

	key.into_iter().chain(configs).collect()
}

/// The file's permission bits, if any of `bits` is set in them.
#[cfg(unix)]
fn readable(path: &Path, bits: u32) -> Option<u32> {
	use std::os::unix::fs::PermissionsExt;

	let mode = std::fs::metadata(path).ok()?.permissions().mode() & 0o777;
	(mode & bits != 0).then_some(mode)
}

#[cfg(not(unix))]
fn readable(_: &Path, _: u32) -> Option<u32> { None }

#[cfg(test)]
#[cfg(unix)]
mod tests {
	use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};

	use super::warnings;

	fn file(name: &str, mode: u32) -> PathBuf {
		let path = std::env::temp_dir()
			.join(format!("synapse-import-modes-{}-{name}", std::process::id()));
		fs::write(&path, "x").expect("write");
		fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod");
		path
	}

	#[test]
	fn readable_secrets_warn_and_private_ones_dont() {
		let (key, config) = (file("key-open", 0o644), file("yaml-open", 0o644));
		let found = warnings(&key, std::slice::from_ref(&config));
		assert_eq!(found.len(), 2, "{found:?}");
		assert!(
			found[0].contains("sign as this server") && found[0].contains("644"),
			"{found:?}"
		);
		assert!(found[1].contains("every local user"), "{found:?}");

		let (key, config) = (file("key-shut", 0o600), file("yaml-shut", 0o640));
		assert_eq!(warnings(&key, &[config]), Vec::<String>::new());
		assert!(warnings(&file("key-group", 0o640), &[]).len() == 1);
	}
}
