//! Registration, logins (OIDC, LDAP), email, uploads, and what has no target.

use serde_yaml::Value;
use url::Url;

use super::{Out, network::flow, string, strings};
use crate::config::units::size;

/// Synapse's `max_upload_size` default.
const SYNAPSE_MAX_UPLOAD: u64 = 50 * 1024 * 1024;

pub(super) fn translate(out: &mut Out<'_>) {
	registration(out);
	uploads(out);
	email(out);
	oidc(out);
	ldap(out);
	nothing_to_map(out);
}

fn registration(out: &mut Out<'_>) {
	let open = out
		.take("enable_registration")
		.and_then(Value::as_bool)
		.unwrap_or(false);

	let token = out
		.take("registration_requires_token")
		.and_then(Value::as_bool)
		.unwrap_or(false);

	out.set("global", "allow_registration", open);
	match (open, token) {
		| (true, true) => out.note(
			"global",
			"registration_requires_token: the import carries Synapse's tokens over; \
			 registration_token adds a fixed one",
		),
		| (true, false) => out.note(
			"global",
			"Synapse allowed registration without a token; tuwunel also needs \
			 yes_i_am_very_very_sure_i_want_an_open_registration_server_prone_to_abuse = true",
		),
		| _ => {},
	}

	if out.take("registration_shared_secret").is_some() {
		out.note(
			"global",
			"registration_shared_secret has no equivalent: create users with the admin room's \
			 `!admin users create-user`",
		);
	}

	if let Some(guests) = out
		.take("allow_guest_access")
		.and_then(Value::as_bool)
	{
		out.set("global", "allow_guest_registration", guests);
	}

	if let Some(rooms) = out.take("auto_join_rooms") {
		out.set("global", "auto_join_rooms", strings(rooms));
	}
}

fn uploads(out: &mut Out<'_>) {
	let bytes = out.take("max_upload_size").and_then(size);
	if bytes.is_none() {
		out.note("global", "Synapse's default max_upload_size, 50M; tuwunel's default is 24 MiB");
	}

	let bytes = bytes.unwrap_or(SYNAPSE_MAX_UPLOAD);
	out.set("global", "max_request_size", i64::try_from(bytes).unwrap_or(i64::MAX));
}

/// Synapse's `email:` block as tuwunel's SMTP URL. tuwunel sends verification
/// mail only: no notifications.
fn email(out: &mut Out<'_>) {
	let Some(email) = out.take("email").filter(|e| e.is_mapping()) else {
		return;
	};

	let field = |key: &str| email.get(key).and_then(string);
	let Some(host) = field("smtp_host") else {
		out.note("global.smtp", "email: has no smtp_host, so nothing to translate");
		return;
	};

	let implicit_tls = email.get("force_tls").and_then(Value::as_bool) == Some(true);
	let scheme = if implicit_tls { "smtps" } else { "smtp" };
	let port = field("smtp_port")
		.map(|p| format!(":{p}"))
		.unwrap_or_default();
	let Ok(mut uri) = Url::parse(&format!("{scheme}://{host}{port}")) else {
		out.note("global.smtp", format!("email.smtp_host {host:?} isn't a host name"));
		return;
	};

	// Url percent-encodes the userinfo, which tuwunel expects.
	if let Some(user) = field("smtp_user") {
		_ = uri.set_username(&user);
		_ = uri.set_password(field("smtp_pass").as_deref());
	}

	if email
		.get("require_transport_security")
		.and_then(Value::as_bool)
		== Some(false)
	{
		out.note(
			"global.smtp",
			"require_transport_security: false; tuwunel may still insist on STARTTLS",
		);
	}

	out.set("global.smtp", "connection_uri", uri.as_str());
	if let Some(from) = field("notif_from") {
		let app = field("app_name").unwrap_or_else(|| "Matrix".to_owned());
		out.set("global.smtp", "sender", from.replace("%(app)s", &app));
	}
}

/// Each enabled provider as an `identity_provider` entry. The import matches
/// a user's Synapse SSO link to the entry with the same issuer.
fn oidc(out: &mut Out<'_>) {
	let legacy = out
		.take("oidc_config")
		.filter(|p| p.get("enabled").and_then(Value::as_bool) == Some(true));

	let listed = out
		.take("oidc_providers")
		.and_then(Value::as_sequence)
		.into_iter()
		.flatten()
		.filter(|p| p.get("enabled").and_then(Value::as_bool) != Some(false));

	for provider in legacy.into_iter().chain(listed) {
		let field = |key: &str| provider.get(key).and_then(string);
		let Some(issuer) = field("issuer") else {
			continue;
		};

		let brand = field("idp_brand")
			.or_else(|| field("idp_id"))
			.unwrap_or_else(|| "oidc".to_owned());

		let mut lines = vec![
			"# The IdP's redirect URI changes from Synapse's /_synapse/client/oidc/callback to \
			 tuwunel's callback_url"
				.to_owned(),
			format!("brand = {}", toml::Value::from(brand)),
			format!("issuer_url = {}", toml::Value::from(issuer)),
		];

		for (synapse, ours) in [
			("client_id", "client_id"),
			("client_secret", "client_secret"),
			("client_secret_path", "client_secret_file"),
		] {
			if let Some(value) = field(synapse) {
				lines.push(format!("{ours} = {}", toml::Value::from(value)));
			}
		}

		let discover = provider
			.get("discover")
			.and_then(Value::as_bool)
			.unwrap_or(true);
		lines.push(format!("discovery = {discover}"));
		if let Some(mapping) = provider.get("user_mapping_provider") {
			lines.push(format!("# user_mapping_provider not translated: {}", flow(mapping)));
		}

		out.table("global.identity_provider", lines);
	}
}

/// matrix-synapse-ldap3's config as tuwunel's `[global.ldap]`.
fn ldap(out: &mut Out<'_>) {
	let ldap = out
		.take("modules")
		.and_then(Value::as_sequence)
		.into_iter()
		.flatten()
		.find(|m| {
			m.get("module")
				.and_then(Value::as_str)
				.is_some_and(|name| name.contains("ldap_auth_provider"))
		})
		.and_then(|m| m.get("config"));

	let Some(ldap) = ldap else {
		return;
	};

	let field = |key: &str| ldap.get(key).and_then(string);
	out.set("global.ldap", "enable", true);
	for (synapse, ours) in [
		("uri", "uri"),
		("base", "base_dn"),
		("bind_dn", "bind_dn"),
		("filter", "filter"),
	] {
		if let Some(value) = field(synapse) {
			out.set("global.ldap", ours, value);
		}
	}

	if let Some(uid) = ldap
		.get("attributes")
		.and_then(|a| a.get("uid"))
		.and_then(string)
	{
		out.set("global.ldap", "uid_attribute", uid);
	}

	if field("bind_password").is_some() {
		out.note("global.ldap", "bind_password: write it to a file and set bind_password_file");
	}
}

fn nothing_to_map(out: &mut Out<'_>) {
	for (key, why) in [
		("retention", "tuwunel never purges history by retention policy"),
		("media_retention", "tuwunel doesn't purge old media"),
		(
			"media_storage_providers",
			"copy the provider's media into media_store_path before the import",
		),
		("password_providers", "tuwunel runs no Synapse modules"),
		("saml2_config", "tuwunel has no SAML login"),
		("cas_config", "tuwunel has no CAS login"),
	] {
		if out.take(key).is_some() {
			out.note("global", format!("{key}: {why}"));
		}
	}
}
