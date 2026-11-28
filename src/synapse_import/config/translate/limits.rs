//! Rate limits, and the appservice registrations the import carries itself.

use serde_yaml::Value;

use super::{Out, strings};

/// Synapse's `rc_login` buckets and tuwunel's `[global.rate_limiting.login.*]`.
const LOGIN: &[(&str, &str)] =
	&[("address", "address"), ("account", "account"), ("failed_attempts", "failed")];

/// Synapse's other limiters; tuwunel has none of them.
const UNMAPPED: &[&str] = &[
	"rc_message",
	"rc_registration",
	"rc_registration_token_validity",
	"rc_joins",
	"rc_joins_per_room",
	"rc_invites",
	"rc_admin_redaction",
	"rc_room_creation",
	"rc_3pid_validation",
	"rc_federation",
	"rc_media_create",
	"rc_reports",
	"rc_presence",
	"rc_delayed_event_mgmt",
	"federation_rr_transactions_per_room_per_second",
];

pub(super) fn translate(out: &mut Out<'_>) {
	login_limits(out);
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

		if let Some(burst) = bucket.get("burst_count").and_then(Value::as_i64) {
			out.set(&section, "burst_count", burst);
		}
	}
}

fn other_limits(out: &mut Out<'_>) {
	let unmapped: Vec<&str> = UNMAPPED
		.iter()
		.copied()
		.filter(|key| out.take(key).is_some())
		.collect();

	if !unmapped.is_empty() {
		out.note(
			"global.rate_limiting",
			format!("{}: tuwunel has no such limits; only rc_login maps", unmapped.join(", ")),
		);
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
