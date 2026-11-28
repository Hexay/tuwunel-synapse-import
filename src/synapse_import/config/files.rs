//! Synapse's own way of reading `-c` arguments: each path is a file, or a
//! directory whose `*.yaml` files are read in name order (the Debian package
//! runs `-c homeserver.yaml -c conf.d/`); later files replace earlier ones'
//! top-level keys whole.

use std::path::{Path, PathBuf};

use serde_yaml::{Mapping, Value};
use tuwunel_core::{Err, Result, err};

/// The merged top-level keys, and what was left out or taken from a worker
/// on the way.
#[derive(Debug, Default)]
pub(super) struct Merged {
	pub(super) keys: Mapping,
	pub(super) read: Vec<PathBuf>,
	pub(super) ignored: Vec<String>,
	workers: Vec<Worker>,
}

/// A worker's file: only a media worker's `media_store_path` matters here.
#[derive(Debug)]
struct Worker {
	path: PathBuf,
	keys: Mapping,
}

pub(super) fn read(paths: &[PathBuf]) -> Result<Merged> {
	let mut merged = Merged::default();
	for path in expand(paths, &mut merged.ignored)? {
		let contents = std::fs::read_to_string(&path)
			.map_err(|e| err!("Cannot read Synapse config {path:?}: {e}"))?;

		merge(&mut merged, &path, &contents)?;
	}

	resolve_workers(&mut merged)?;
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
		merged
			.workers
			.push(Worker { path: path.to_owned(), keys });
		return Ok(());
	}

	merged.keys.extend(keys);
	merged.read.push(path.to_owned());
	Ok(())
}

/// Leaves out the workers' files, except a media worker's `media_store_path`:
/// it stores uploads where its own file says, replacing the main one's.
pub(super) fn resolve_workers(merged: &mut Merged) -> Result {
	let background = merged
		.keys
		.get("media_instance_running_background_jobs")
		.and_then(Value::as_str);

	let mut store: Option<(&Worker, &Value)> = None;
	for worker in &merged.workers {
		let media = worker.is_media(background);
		match worker.keys.get("media_store_path") {
			| Some(path) if media => match store {
				| Some((first, other)) if other != path => {
					return Err!(
						"media workers {} and {} keep media in different directories ({} and \
						 {}); Synapse needs them to share one",
						first.path.display(),
						worker.path.display(),
						shown(other),
						shown(path)
					);
				},
				| _ => store = Some((worker, path)),
			},
			| _ => merged.ignored.push(format!(
				"{} is a worker's config (it sets worker_app or worker_name), so it was not \
				 merged{}",
				worker.path.display(),
				if media { "" } else { "; it is not a media worker" }
			)),
		}
	}

	let Some((worker, path)) = store else {
		return Ok(());
	};

	let main = merged.keys.get("media_store_path");
	let main_serves = merged
		.keys
		.get("enable_media_repo")
		.and_then(Value::as_bool)
		!= Some(false);

	if main.is_some_and(|main| main != path) && main_serves {
		return Err!(
			"the media worker {} keeps media in {}, the main process in {} and it still serves \
			 media (enable_media_repo is not false); copy one store into the other first",
			worker.path.display(),
			shown(path),
			main.map_or_else(String::new, shown)
		);
	}

	merged.ignored.push(format!(
		"media_store_path {} is the media worker's ({})",
		shown(path),
		worker.path.display()
	));
	merged
		.keys
		.insert("media_store_path".into(), path.clone());

	Ok(())
}

impl Worker {
	/// A dedicated media repository, a generic worker told to serve media, or
	/// the one the main config names for the media background jobs.
	fn is_media(&self, background: Option<&str>) -> bool {
		let get = |key: &str| self.keys.get(key);
		get("worker_app").and_then(Value::as_str) == Some("synapse.app.media_repository")
			|| get("enable_media_repo").and_then(Value::as_bool) == Some(true)
			|| background
				.is_some_and(|name| get("worker_name").and_then(Value::as_str) == Some(name))
	}
}

fn shown(value: &Value) -> String {
	value
		.as_str()
		.map_or_else(|| format!("{value:?}"), str::to_owned)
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

	use tuwunel_core::Result;

	use super::{Merged, merge, read, resolve_workers};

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

	fn merged(files: &[(&str, &str)]) -> Result<Merged> {
		let mut merged = Merged::default();
		for (name, contents) in files {
			merge(&mut merged, Path::new(name), contents)?;
		}

		resolve_workers(&mut merged).map(|()| merged)
	}

	#[test]
	fn worker_configs_are_left_out() {
		let worker = "worker_app: synapse.app.generic_worker\nmedia_store_path: /w\n";
		let merged = merged(&[("w.yaml", worker)]).expect("skipped, not refused");
		assert!(merged.keys.is_empty());
		assert!(merged.ignored[0].contains("not a media worker"), "{:?}", merged.ignored);
	}

	#[test]
	fn a_media_workers_store_replaces_the_main_one() {
		let main = "media_store_path: /main\nenable_media_repo: false\n";
		let media = [
			"worker_app: synapse.app.media_repository\nmedia_store_path: /media\n",
			"worker_app: synapse.app.generic_worker\nenable_media_repo: true\nmedia_store_path: \
			 /media\n",
			"worker_app: synapse.app.generic_worker\nworker_name: m1\nmedia_store_path: /media\n",
		];

		for worker in media {
			let main = format!("{main}media_instance_running_background_jobs: m1\n");
			let merged = merged(&[("w.yaml", worker), ("hs.yaml", &main)]).expect(worker);
			assert_eq!(merged.keys["media_store_path"].as_str(), Some("/media"), "{worker}");
			assert!(
				merged.ignored[0].contains("media worker's (w.yaml)"),
				"{:?}",
				merged.ignored
			);
		}
	}

	#[test]
	fn media_stores_that_disagree_are_refused() {
		let worker = |path: &str| {
			format!("worker_app: synapse.app.media_repository\nmedia_store_path: {path}\n")
		};

		merged(&[("a.yaml", &worker("/a")), ("b.yaml", &worker("/b"))]).unwrap_err();
		merged(&[("a.yaml", &worker("/a")), ("hs.yaml", "media_store_path: /m\n")]).unwrap_err();
		merged(&[("a.yaml", &worker("/a")), ("b.yaml", &worker("/a"))]).expect("one store");
	}

	#[test]
	fn empty_and_non_map_files_are_refused_as_synapse_does() {
		for contents in ["", "- a\n- b\n", "just text"] {
			merge(&mut Merged::default(), Path::new("x.yaml"), contents).unwrap_err();
		}
	}
}
