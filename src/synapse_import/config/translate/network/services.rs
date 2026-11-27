//! TURN and URL previews.

use serde_yaml::Value;

use super::{
	super::{Out, string, strings},
	flow,
};
use crate::config::units::{duration_ms, size};

pub(super) fn turn(out: &mut Out<'_>) {
	if let Some(uris) = out.take("turn_uris") {
		out.set("global", "turn_uris", strings(uris));
	}

	for (synapse, ours) in [
		("turn_shared_secret", "turn_secret"),
		("turn_username", "turn_username"),
		("turn_password", "turn_password"),
	] {
		if let Some(value) = out.take(synapse).and_then(string) {
			out.set("global", ours, value);
		}
	}

	if let Some(path) = out
		.take("turn_shared_secret_path")
		.and_then(string)
	{
		out.set("global", "turn_secret_file", path);
	}

	if let Some(ms) = out
		.take("turn_user_lifetime")
		.and_then(duration_ms)
	{
		out.set("global", "turn_ttl", i64::try_from(ms / 1000).unwrap_or(i64::MAX));
	}

	if let Some(guests) = out
		.take("turn_allow_guests")
		.and_then(Value::as_bool)
	{
		out.set("global", "turn_allow_guests", guests);
	}
}

/// Synapse previews any URL once enabled, minus its blacklists; tuwunel
/// previews only what an allowlist names.
pub(super) fn url_previews(out: &mut Out<'_>) {
	let enabled = out
		.take("url_preview_enabled")
		.and_then(Value::as_bool)
		.unwrap_or(false);

	let url_denylist = out.take("url_preview_url_blacklist");
	let ip_allowlist = out.take("url_preview_ip_range_whitelist");
	let spider_size = out.take("max_spider_size");
	let languages = out.take("url_preview_accept_language");
	if !enabled {
		return;
	}

	out.note("global", "url_preview_enabled: every domain, as Synapse allowed");
	out.set("global", "url_preview_domain_explicit_allowlist", vec!["*"]);

	let mut domains = Vec::new();
	for rule in url_denylist
		.and_then(Value::as_sequence)
		.into_iter()
		.flatten()
	{
		match rule.get("netloc").and_then(string) {
			| Some(netloc) if rule.as_mapping().is_some_and(|r| r.len() == 1) =>
				domains.push(netloc),
			| _ => out.note(
				"global",
				format!("url_preview_url_blacklist rule not translated: {}", flow(rule)),
			),
		}
	}

	if !domains.is_empty() {
		out.set("global", "url_preview_domain_explicit_denylist", domains);
	}

	if ip_allowlist.is_some() {
		out.note("global", "url_preview_ip_range_whitelist has no equivalent");
	}

	if let Some(bytes) = spider_size.and_then(size) {
		out.set(
			"global",
			"url_preview_max_spider_size",
			i64::try_from(bytes).unwrap_or(i64::MAX),
		);
	}

	if let Some(languages) = languages {
		out.set("global", "url_preview_accept_language", strings(languages).join(", "));
	}
}
