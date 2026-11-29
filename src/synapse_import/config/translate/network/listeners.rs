//! Listeners: ports, addresses and which client address to trust.

use serde_yaml::Value;

use super::super::{Out, strings};

/// Synapse's HTTP listeners serving clients or federation become tuwunel's
/// ports; tuwunel serves both on each.
pub(super) fn listeners(out: &mut Out<'_>) {
	let Some(listeners) = out.take("listeners").and_then(Value::as_sequence) else {
		return;
	};

	let mut ports = Vec::new();
	let mut addresses = Vec::new();
	let (mut proxied, mut direct) = (Vec::new(), Vec::new());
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

		let forwarded = listener
			.get("x_forwarded")
			.and_then(Value::as_bool)
			== Some(true);
		let side = if forwarded { &mut proxied } else { &mut direct };
		side.push(port);
	}

	forwarded_for(out, &proxied, &direct);

	if !ports.is_empty() {
		out.set("global", "port", ports);
	}

	if !addresses.is_empty() {
		out.set("global", "address", addresses);
	}
}

/// Synapse trusted the leftmost X-Forwarded-For, which a client writes;
/// tuwunel's rightmost is the one the proxy appended. tuwunel has one
/// ip_source for every address and port it binds (each address with each
/// port), so the header is trusted only when Synapse trusted it everywhere:
/// otherwise a client reaching a direct listener could pick its own address
/// for rate limits and appservice ip_range_whitelist.
fn forwarded_for(out: &mut Out<'_>, proxied: &[i64], direct: &[i64]) {
	if proxied.is_empty() {
		return;
	}

	if !direct.is_empty() {
		out.note(
			"global",
			format!(
				"x_forwarded is set on port(s) {proxied:?} but not {direct:?}: ip_source is \
				 left at its default, because tuwunel would trust X-Forwarded-For on every \
				 port. Put every port behind the proxy, then set ip_source = \
				 \"rightmost_x_forwarded_for\""
			),
		);
		return;
	}

	out.note(
		"global",
		"x_forwarded: behind a reverse proxy, as Synapse was. ip_source makes logins' rate \
		 limits and appservice ip_range_whitelist see the client's address; the proxy must set \
		 X-Forwarded-For, or set ip_source to the header it does write",
	);
	out.set("global", "ip_source", "rightmost_x_forwarded_for");
}
