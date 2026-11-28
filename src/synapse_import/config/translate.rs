//! `--translate-synapse-config`: a tuwunel config from Synapse's, with a
//! comment for each setting that maps only in part or not at all. Settings
//! the import itself reads (media, keys) need nothing here; appservices get a
//! note, since the import carries them.

mod accounts;
mod limits;
mod media;
mod network;
mod sso;
#[cfg(test)]
mod tests;

use std::{
	collections::{BTreeMap, BTreeSet},
	fmt::Write,
};

use serde_yaml::{Mapping, Value};

/// Top-level keys the import reads itself, or that only matter to Synapse's
/// own process; left out of the "not translated" list.
const NOTHING_TO_DO: &[&str] = &[
	"database",
	"databases",
	"experimental_features",
	"log_config",
	"macaroon_secret_key",
	"form_secret",
	"matrix_authentication_service",
	"media_store_path",
	"old_signing_keys",
	"pid_file",
	"report_stats",
	"signing_key_path",
	"suppress_key_server_warning",
];

pub(super) fn translate(keys: &Mapping, warnings: &[String]) -> String {
	let mut out = Out::new(keys);
	network::translate(&mut out);
	accounts::translate(&mut out);
	limits::translate(&mut out);
	media::translate(&mut out);
	out.render(warnings)
}

/// The config being written, section by section, and which Synapse keys it
/// has accounted for.
pub(super) struct Out<'a> {
	keys: &'a Mapping,
	sections: BTreeMap<String, Vec<String>>,
	tables: Vec<(String, Vec<String>)>,
	used: BTreeSet<&'a str>,
}

impl<'a> Out<'a> {
	fn new(keys: &'a Mapping) -> Self {
		Self {
			keys,
			sections: BTreeMap::new(),
			tables: Vec::new(),
			used: NOTHING_TO_DO.iter().copied().collect(),
		}
	}

	/// Synapse's top-level `key`, marked as accounted for.
	pub(super) fn take(&mut self, key: &'a str) -> Option<&'a Value> {
		self.used.insert(key);
		self.keys
			.get(key)
			.filter(|value| !value.is_null())
	}

	pub(super) fn set(&mut self, section: &str, key: &str, value: impl Into<toml::Value>) {
		let line = format!("{key} = {}", value.into());
		self.lines(section).push(line);
	}

	pub(super) fn note(&mut self, section: &str, text: impl AsRef<str>) {
		let line = format!("# {}", text.as_ref());
		self.lines(section).push(line);
	}

	/// An `[[array]]` entry, rendered after the plain sections.
	pub(super) fn table(&mut self, header: &str, lines: Vec<String>) {
		self.tables.push((format!("[[{header}]]"), lines));
	}

	fn lines(&mut self, section: &str) -> &mut Vec<String> {
		self.sections
			.entry(section.to_owned())
			.or_default()
	}

	fn render(mut self, warnings: &[String]) -> String {
		let mut text = String::from(
			"# Written by tuwunel --translate-synapse-config from Synapse's config. Review \
			 every\n# comment, then add the settings tuwunel needs that Synapse had no \
			 equivalent for.\n",
		);

		for warning in warnings {
			_ = writeln!(text, "# warning: {warning}");
		}

		let untranslated: Vec<&str> = self
			.keys
			.keys()
			.filter_map(Value::as_str)
			.filter(|key| !self.used.contains(key))
			.collect();

		if !untranslated.is_empty() {
			let note = format!("not translated: {}", untranslated.join(", "));
			self.note("global", note);
		}

		let global = self.sections.remove("global").unwrap_or_default();
		let sections = self
			.sections
			.into_iter()
			.map(|(name, lines)| (format!("[{name}]"), lines));

		for (header, lines) in std::iter::once(("[global]".to_owned(), global))
			.chain(sections)
			.chain(self.tables)
		{
			_ = writeln!(text, "\n{header}");
			for line in lines {
				_ = writeln!(text, "{line}");
			}
		}

		text
	}
}

/// A string-valued setting, for `toml::Value`'s sake.
pub(super) fn string(value: &Value) -> Option<String> {
	match value {
		| Value::String(s) => Some(s.clone()),
		| Value::Number(n) => Some(n.to_string()),
		| Value::Bool(b) => Some(b.to_string()),
		| _ => None,
	}
}

pub(super) fn strings(value: &Value) -> Vec<String> {
	value
		.as_sequence()
		.map(|items| items.iter().filter_map(string).collect())
		.unwrap_or_default()
}
