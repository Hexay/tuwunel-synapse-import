//! Identity, listeners, discovery, federation policy, TURN, URL previews.

use serde_yaml::Value;
use url::Url;

use super::{Out, string, strings};
use crate::config::units::{duration_ms, size};

pub(super) fn translate(out: &mut Out<'_>) {
	identity(out);
	listeners(out);
	discovery(out);
	federation(out);
	presence_and_directory(out);
	turn(out);
	url_previews(out);
	ip_ranges(out);
}

/// tuwunel has one denylist for every outbound request, where Synapse had
/// one for federation and one for previews.
fn ip_ranges(out: &mut Out<'_>) {
	let previews = out
		.take("url_preview_enabled")
		.and_then(Value::as_bool)
		== Some(true);
	let preview_ranges = out
		.take("url_preview_ip_range_blacklist")
		.filter(|_| previews);
	let mut ranges: Vec<String> = Vec::new();
	for range in out
		.take("ip_range_blacklist")
		.into_iter()
		.chain(preview_ranges)
		.flat_map(strings)
	{
		if !ranges.contains(&range) {
			ranges.push(range);
		}
	}

	if !ranges.is_empty() {
		out.note("global", "ip_range_blacklist and url_preview_ip_range_blacklist, merged");
		out.set("global", "ip_range_denylist", ranges);
	}
}

fn identity(out: &mut Out<'_>) {
	if let Some(name) = out.take("server_name").and_then(string) {
		out.set("global", "server_name", name);
	}

	if let Some(path) = out.take("signing_key_path").and_then(string) {
		out.set("global", "signing_key_path", path);
	}

	out.note("global", "database_path: a new, empty directory for tuwunel's database");
	out.set("global", "database_path", "/var/lib/tuwunel");

	let pepper = out
		.take("password_config")
		.and_then(|c| c.get("pepper"))
		.and_then(string);

	if let Some(pepper) = pepper {
		out.set("global", "imported_bcrypt_pepper", pepper);
	}

	if let Some(version) = out.take("default_room_version").and_then(string) {
		out.set("global", "default_room_version", version);
	}
}

/// Synapse's HTTP listeners serving clients or federation become tuwunel's
/// ports; tuwunel serves both on each.
fn listeners(out: &mut Out<'_>) {
	let Some(listeners) = out.take("listeners").and_then(Value::as_sequence) else {
		return;
	};

	let mut ports = Vec::new();
	let mut addresses = Vec::new();
	for listener in listeners {
		let serves = |name: &str| {
			listener
				.get("resources")
				.and_then(Value::as_sequence)
				.into_iter()
				.flatten()
				.flat_map(|r| r.get("names").map(strings).unwrap_or_default())
				.any(|n| n == name)
		};

		let http = listener
			.get("type")
			.and_then(Value::as_str)
			.unwrap_or("http")
			== "http";
		let Some(port) = listener.get("port").and_then(Value::as_i64) else {
			continue;
		};

		if !http || !(serves("client") || serves("federation")) {
			continue;
		}

		ports.push(port);
		for address in listener
			.get("bind_addresses")
			.map(strings)
			.unwrap_or_default()
		{
			if !addresses.contains(&address) {
				addresses.push(address);
			}
		}

		if listener
			.get("x_forwarded")
			.and_then(Value::as_bool)
			== Some(true)
		{
			out.note("global", format!("port {port}: behind a reverse proxy, as Synapse was"));
		}
	}

	if !ports.is_empty() {
		out.set("global", "port", ports);
	}

	if !addresses.is_empty() {
		out.set("global", "address", addresses);
	}
}

/// Synapse serves the client well-known from public_baseurl, and the server
/// one only with serve_server_wellknown.
fn discovery(out: &mut Out<'_>) {
	let base = out
		.take("public_baseurl")
		.and_then(string)
		.and_then(|url| Url::parse(&url).ok());

	let serve_server = out
		.take("serve_server_wellknown")
		.and_then(Value::as_bool)
		.unwrap_or(false);

	let Some(base) = base else {
		return;
	};

	out.set("global.well_known", "client", base.as_str().trim_end_matches('/'));
	if let (true, Some(host)) = (serve_server, base.host_str()) {
		let port = base.port_or_known_default().unwrap_or(443);
		out.note("global.well_known", "Synapse served this itself (serve_server_wellknown)");
		out.set("global.well_known", "server", format!("{host}:{port}"));
	}
}

fn federation(out: &mut Out<'_>) {
	if let Some(allowed) = out.take("federation_domain_whitelist") {
		let patterns: Vec<String> = strings(allowed)
			.iter()
			.map(|name| format!("^{}$", name.replace('.', "\\.")))
			.collect();

		out.note(
			"global",
			"federation_domain_whitelist; this server's own name is always allowed",
		);
		out.set("global", "allowed_remote_server_names_experimental", patterns);
	}

	if let Some(trusted) = out.take("trusted_key_servers") {
		let names: Vec<String> = trusted
			.as_sequence()
			.into_iter()
			.flatten()
			.filter_map(|server| server.get("server_name").and_then(string))
			.collect();

		out.set("global", "trusted_servers", names);
	}

	if out
		.take("federation_verify_certificates")
		.and_then(Value::as_bool)
		== Some(false)
	{
		out.note("global", "federation_verify_certificates: false has no tuwunel equivalent");
	}

	let profiles = out.take("allow_profile_lookup_over_federation");
	if let Some(allow) = profiles.and_then(Value::as_bool) {
		out.set("global", "allow_inbound_profile_lookup_federation_requests", allow);
	}

	if let Some(require) = out
		.take("require_auth_for_profile_requests")
		.and_then(Value::as_bool)
	{
		out.set("global", "require_auth_for_profile_requests", require);
	}

	if out
		.take("limit_profile_requests_to_users_who_share_rooms")
		.and_then(Value::as_bool)
		== Some(true)
	{
		out.note("global", "limit_profile_requests_to_users_who_share_rooms has no equivalent");
	}
}

fn presence_and_directory(out: &mut Out<'_>) {
	let presence = out
		.take("presence")
		.and_then(|p| p.get("enabled"))
		.and_then(Value::as_bool);

	if let Some(enabled) = presence {
		for key in ["allow_local_presence", "allow_incoming_presence", "allow_outgoing_presence"]
		{
			out.set("global", key, enabled);
		}
	}

	for (synapse, ours) in [
		(
			"allow_public_rooms_over_federation",
			"allow_public_room_directory_over_federation",
		),
		("allow_public_rooms_without_auth", "allow_public_room_directory_without_auth"),
	] {
		if let Some(allow) = out.take(synapse).and_then(Value::as_bool) {
			out.set("global", ours, allow);
		}
	}
}

fn turn(out: &mut Out<'_>) {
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
fn url_previews(out: &mut Out<'_>) {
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

/// A YAML value on one line, for a comment.
pub(super) fn flow(value: &Value) -> String { serde_json::to_string(value).unwrap_or_default() }
