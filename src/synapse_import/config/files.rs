//! Synapse's own way of reading `-c` arguments: each path is a file, or a
//! directory whose `*.yaml` files are read in name order (the Debian package
//! runs `-c homeserver.yaml -c conf.d/`); later files replace earlier ones'
//! top-level keys whole.

use std::path::{Path, PathBuf};

use serde_yaml::{Mapping, Value};
use tuwunel_core::{Err, Result, err};

/// The merged top-level keys, and what was left out on the way.
#[derive(Debug, Default)]
pub(super) struct Merged {
	pub(super) keys: Mapping,
	pub(super) read: Vec<PathBuf>,
	pub(super) ignored: Vec<String>,
}

pub(super) fn read(paths: &[PathBuf]) -> Result<Merged> {
	let mut merged = Merged::default();
	for path in expand(paths, &mut merged.ignored)? {
		let contents = std::fs::read_to_string(&path)
			.map_err(|e| err!("Cannot read Synapse config {path:?}: {e}"))?;

		merge(&mut merged, &path, &contents)?;
	}

	Ok(merged)
}

pub(super) fn merge(merged: &mut Merged, path: &Path, contents: &str) -> Result {
	let keys = match serde_yaml::from_str(contents) {
		| Ok(Value::Mapping(keys)) => keys,
		| Ok(_) => return Err!("Synapse config {path:?} is empty or not a key-value map"),
		| Err(e) => return Err!("Cannot parse Synapse config {path:?}: {e}"),
	};

	// A worker's file only overrides settings for that worker process.
	if keys.contains_key("worker_app") || keys.contains_key("worker_name") {
		merged.ignored.push(format!(
			"{} is a worker's config (it sets worker_app or worker_name), so it was not merged; \
			 settings only a worker had, like a media worker's media_store_path, must also be \
			 in the main config",
			path.display()
		));
		return Ok(());
	}

	merged.keys.extend(keys);
	merged.read.push(path.to_owned());
	Ok(())
}

fn expand(paths: &[PathBuf], ignored: &mut Vec<String>) -> Result<Vec<PathBuf>> {
	let mut files = Vec::new();
	for path in paths {
		if !path.is_dir() {
			files.push(path.clone());
			continue;
		}

		let entries = std::fs::read_dir(path)
			.map_err(|e| err!("Cannot read Synapse config directory {path:?}: {e}"))?;

		let mut found = Vec::new();
		for entry in entries {
			let entry = entry
				.map_err(|e| err!("Cannot read {path:?}: {e}"))?
				.path();
			if entry.is_file() && entry.extension().is_some_and(|ext| ext == "yaml") {
				found.push(entry);
			} else {
				ignored.push(format!(
					"{} is not a .yaml file, so Synapse skips it too",
					entry.display()
				));
			}
		}

		found.sort();
		files.extend(found);
	}

	Ok(files)
}

#[cfg(test)]
mod tests {
	use std::path::{Path, PathBuf};

	use super::{Merged, merge, read};

	fn dir(test: &str, files: &[(&str, &str)]) -> PathBuf {
		let dir = std::env::temp_dir()
			.join(format!("tuwunel-synapse-config-{}-{test}", std::process::id()));
		_ = std::fs::remove_dir_all(&dir);
		std::fs::create_dir_all(dir.join("conf.d")).expect("temp dir is writable");
		for (name, contents) in files {
			std::fs::write(dir.join(name), contents).expect("temp dir is writable");
		}

		dir
	}

	#[test]
	fn debian_layout_merges_conf_d_in_name_order() {
		let dir = dir("debian", &[
			("homeserver.yaml", "signing_key_path: /etc/k\nreport_stats: true\n"),
			("conf.d/server_name.yaml", "server_name: example.com\n"),
			("conf.d/report_stats.yaml", "report_stats: false\n"),
			("conf.d/zz.yaml", "server_name: late.example\n"),
			("conf.d/README", "not yaml"),
		]);

		let merged = read(&[dir.join("homeserver.yaml"), dir.join("conf.d")]).expect("merged");
		assert_eq!(merged.keys["server_name"].as_str(), Some("late.example"));
		assert_eq!(merged.keys["report_stats"].as_bool(), Some(false));
		assert_eq!(merged.read.len(), 4);
		assert!(merged.ignored[0].contains("README"), "{:?}", merged.ignored);
	}

	#[test]
	fn later_files_replace_whole_top_level_keys() {
		let mut merged = Merged::default();
		let path = Path::new("a.yaml");
		merge(&mut merged, path, "email:\n  smtp_host: a\n  smtp_port: 25\n").expect("merged");
		merge(&mut merged, path, "email:\n  smtp_host: b\n").expect("merged");
		assert_eq!(merged.keys["email"]["smtp_host"].as_str(), Some("b"));
		assert!(merged.keys["email"].get("smtp_port").is_none());
	}

	#[test]
	fn worker_configs_are_left_out() {
		let mut merged = Merged::default();
		let worker = "worker_app: synapse.app.generic_worker\nmedia_store_path: /w\n";
		merge(&mut merged, Path::new("media.yaml"), worker).expect("skipped, not refused");
		assert!(merged.keys.is_empty());
		assert!(merged.ignored[0].contains("worker"), "{:?}", merged.ignored);
	}

	#[test]
	fn empty_and_non_map_files_are_refused_as_synapse_does() {
		for contents in ["", "- a\n- b\n", "just text"] {
			merge(&mut Merged::default(), Path::new("x.yaml"), contents).unwrap_err();
		}
	}
}
