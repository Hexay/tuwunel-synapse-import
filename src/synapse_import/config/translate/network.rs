//! Identity, listeners, discovery, federation policy, TURN, URL previews.

mod services;

use serde_yaml::Value;
use url::Url;

use self::services::{turn, url_previews};
use super::{Out, string, strings};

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
	let mut proxied = false;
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
		let bound = listener
			.get("bind_addresses")
			.map(strings)
			.unwrap_or_default();

		if bound.is_empty() {
			out.note(
				"global",
				format!(
					"port {port}: Synapse listened on every interface (no bind_addresses); \
					 tuwunel listens on 127.0.0.1 and ::1 unless address is set, so in a \
					 container set address = [\"0.0.0.0\"]"
				),
			);
		}

		for address in bound {
			if !addresses.contains(&address) {
				addresses.push(address);
			}
		}

		proxied |= listener
			.get("x_forwarded")
			.and_then(Value::as_bool)
			== Some(true);
	}

	// Synapse trusted the leftmost X-Forwarded-For, which a client writes;
	// tuwunel's rightmost is the one the proxy appended.
	if proxied {
		out.note(
			"global",
			"x_forwarded: behind a reverse proxy, as Synapse was. ip_source makes logins' rate \
			 limits and appservice ip_range_whitelist see the client's address; the proxy must \
			 set X-Forwarded-For, or set ip_source to the header it does write",
		);
		out.set("global", "ip_source", "rightmost_x_forwarded_for");
	}

	if !ports.is_empty() {
		out.set("global", "port", ports);
	}

	if !addresses.is_empty() {
		out.set("global", "address", addresses);
	}
}

/// Synapse serves the client well-known from public_baseurl, and the server
/// one only with serve_server_wellknown, from server_name, not public_baseurl
/// (synapse/rest/well_known.py).
fn discovery(out: &mut Out<'_>) {
	let base = out
		.take("public_baseurl")
		.and_then(string)
		.and_then(|url| Url::parse(&url).ok());

	let serve_server = out
		.take("serve_server_wellknown")
		.and_then(Value::as_bool)
		.unwrap_or(false);

	if let Some(base) = base {
		out.set("global.well_known", "client", base.as_str().trim_end_matches('/'));
	}

	if let (true, Some(server_name)) = (serve_server, out.take("server_name").and_then(string)) {
		out.note("global.well_known", "Synapse served this itself (serve_server_wellknown)");
		out.set("global.well_known", "server", server_well_known(&server_name));
	}
}

/// Synapse's `m.server`: the server name, on port 443 unless it names a port.
pub(super) fn server_well_known(server_name: &str) -> String {
	let has_port = server_name.rfind(':').is_some_and(|colon| {
		server_name
			.rfind(']')
			.is_none_or(|bracket| colon > bracket)
	});

	if has_port {
		server_name.to_owned()
	} else {
		format!("{server_name}:443")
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

/// A YAML value on one line, for a comment.
pub(super) fn flow(value: &Value) -> String { serde_json::to_string(value).unwrap_or_default() }
