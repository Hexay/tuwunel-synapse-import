//! Rate limits, and the appservice registrations the import carries itself.

use serde_yaml::Value;
use tuwunel_core::utils::math::usize_from_f64;

use super::{Out, network::flow, strings};

/// Synapse's `rc_login` buckets and tuwunel's `[global.rate_limiting.login.*]`.
const LOGIN: &[(&str, &str)] =
	&[("address", "address"), ("account", "account"), ("failed_attempts", "failed")];

/// Synapse's other limiters and what tuwunel has instead.
const UNMAPPED: &[(&str, &str)] = &[
	("rc_message", "no limit on sending events"),
	(
		"rc_registration",
		"no limit on registration attempts; registration.token gates sign-up",
	),
	("rc_registration_token_validity", "no limit on registration token checks"),
	("rc_joins", "no limit on joins"),
	("rc_joins_per_room", "no limit on joins"),
	("rc_invites", "no limit on invites"),
	("rc_third_party_invite", "no third-party invites"),
	("rc_admin_redaction", "no limit on redactions"),
	("rc_room_creation", "no limit on room creation"),
	("rc_3pid_validation", "no limit on 3PID validation"),
	("rc_federation", "no per-origin throttle on inbound federation"),
	("rc_reports", "no limit on reports"),
	(
		"rc_presence",
		"no limit on presence updates; presence.allow_local turns them off",
	),
	("rc_delayed_event_mgmt", "no limit on managing delayed events"),
	(
		"federation_rr_transactions_per_room_per_second",
		"no rate for outgoing receipts; read_receipts.allow_outgoing turns them off",
	),
];

pub(super) fn translate(out: &mut Out<'_>) {
	login_limits(out);
	media_limits(out);
	other_limits(out);
	appservices(out);
}

fn login_limits(out: &mut Out<'_>) {
	let Some(login) = out.take("rc_login") else {
		return;
	};

	for (synapse, ours) in LOGIN {
		let Some(bucket) = login.get(*synapse) else {
			continue;
		};

		let section = format!("global.rate_limiting.login.{ours}");
		if let Some(rate) = bucket.get("per_second").and_then(Value::as_f64) {
			out.set(&section, "per_second", rate);
		}

		if let Some(burst) = bucket.get("burst_count").and_then(burst_count) {
			out.set(&section, "burst_count", burst);
		}

		if *synapse == "failed_attempts" {
			out.note(
				&section,
				"Synapse counts failed_attempts per account; tuwunel per account and client \
				 address (an IPv6 /64), so a guesser with N addresses gets N times burst_count",
			);
		}
	}
}

/// Synapse reads a burst count as `int(...)`, which truncates.
fn burst_count(value: &Value) -> Option<i64> {
	value
		.as_i64()
		.or_else(|| value.as_f64().map(|burst| whole(burst.max(0.0))))
}

/// tuwunel's two settings are whole numbers, and a 0 turns its limit off where
/// Synapse's refuses every create; `max_pending_uploads = 0` refuses them
/// instead. A fractional rate rounds up, the nearest that still limits.
fn media_limits(out: &mut Out<'_>) {
	let Some(limit) = out.take("rc_media_create") else {
		return;
	};

	let per_second = limit.get("per_second").and_then(Value::as_f64);
	let burst = limit.get("burst_count").and_then(burst_count);
	if per_second.is_some_and(|rate| rate <= 0.0) || burst.is_some_and(|burst| burst <= 0) {
		out.set("global.media", "max_pending_uploads", 0_i64);
		out.note(
			"global.media",
			format!(
				"rc_media_create {}: Synapse refuses every /create at a 0; tuwunel's 0 turns \
				 the limit off, so max_pending_uploads = 0 refuses them instead",
				flow(limit)
			),
		);
		return;
	}

	if let Some(rate) = per_second {
		let whole = whole_rate(rate);
		out.set("global.media", "rc_create_per_second", whole);
		if rate.fract() > 0.0 {
			out.note(
				"global.media",
				format!(
					"rc_media_create.per_second {rate} rounded up to {whole}: tuwunel takes a \
					 whole number"
				),
			);
		}
	}

	if let Some(burst) = burst {
		out.set("global.media", "rc_create_burst_count", burst.min(i64::from(u32::MAX)));
	}
}

fn whole_rate(rate: f64) -> i64 { whole(rate.ceil()).min(i64::from(u32::MAX)) }

/// A nonnegative float truncated; past `i64` saturates.
fn whole(value: f64) -> i64 {
	usize_from_f64(value)
		.ok()
		.and_then(|value| i64::try_from(value).ok())
		.unwrap_or(i64::MAX)
}

fn other_limits(out: &mut Out<'_>) {
	for (key, instead) in UNMAPPED {
		if let Some(value) = out.take(key) {
			out.note(
				"global.rate_limiting",
				format!("{key} {} not translated: tuwunel has {instead}", flow(value)),
			);
		}
	}
}

/// The import writes each registration into tuwunel's database; the same id
/// in `[global.appservice]` or `appservice_dir` would stop tuwunel starting.
fn appservices(out: &mut Out<'_>) {
	let files = out
		.take("app_service_config_files")
		.map(strings)
		.unwrap_or_default();

	if files.is_empty() {
		return;
	}

	out.note(
		"global",
		format!(
			"app_service_config_files ({}): the import carries these registrations into the \
			 database, ip_range_whitelist and rate_limited included. Don't also list them under \
			 [global.appservice] or appservice_dir: an id loaded twice stops tuwunel starting",
			files.join(", ")
		),
	);

	if out
		.take("track_appservice_user_ips")
		.and_then(Value::as_bool)
		== Some(true)
	{
		out.note("global", "track_appservice_user_ips has no equivalent");
	}
}
