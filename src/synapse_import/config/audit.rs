//! What Synapse's config means for the import, decided before anything is
//! written: a setting that hides data from the import is a refusal; one that
//! tuwunel handles differently, or not at all, is a warning.
//! `--translate-synapse-config` writes the tuwunel side (`translate.rs`).

use serde_yaml::{Mapping, Value};

#[derive(Debug, Default)]
pub(in super::super) struct Audit {
	pub(in super::super) refusals: Vec<String>,
	pub(in super::super) warnings: Vec<String>,
}

pub(super) fn audit(keys: &Mapping, state_db_given: bool) -> Audit {
	let mut audit = Audit::default();
	media(keys, &mut audit);
	state_database(keys, state_db_given, &mut audit);
	modules(keys, &mut audit);
	logins(keys, &mut audit);
	federation(keys, &mut audit);
	history(keys, &mut audit);
	audit
}

fn media(keys: &Mapping, audit: &mut Audit) {
	let providers = list(keys, "media_storage_providers");
	if !providers.is_empty() {
		audit.refusals.push(format!(
			"media_storage_providers is set ({}): Synapse may have deleted the local copies of \
			 media it moved there, and the import reads only media_store_path. Copy the \
			 provider's files back under media_store_path (for S3: aws s3 sync s3://<bucket>/ \
			 <media_store_path>/), then pass one more config file, last, that sets \
			 media_storage_providers: []",
			names(&providers, "module")
		));
	}

	if keys
		.get("enable_media_repo")
		.and_then(Value::as_bool)
		== Some(false)
	{
		audit.warnings.push(
			"enable_media_repo is false, so a media worker served media: media_store_path is \
			 read from the main config only, so it must name that worker's media store"
				.into(),
		);
	}
}

/// Synapse's `databases:` names each database with the data stores in it.
fn state_database(keys: &Mapping, state_db_given: bool, audit: &mut Audit) {
	let holding = |store: &str| {
		keys.get("databases")
			.and_then(Value::as_mapping)?
			.iter()
			.find(|(_, db)| {
				db.as_mapping().is_some_and(|db| {
					list(db, "data_stores")
						.iter()
						.any(|s| s.as_str() == Some(store))
				})
			})
			.and_then(|(name, _)| name.as_str())
	};

	let split = holding("state").filter(|state| holding("main") != Some(*state));
	match (split, state_db_given) {
		| (Some(name), false) => audit.refusals.push(format!(
			"Synapse keeps its state groups in a separate database (databases.{name}); pass it \
			 as --synapse-state-db"
		)),
		| (None, true) => audit.refusals.push(
			"--synapse-state-db was given, but Synapse's config keeps state groups in its main \
			 database"
				.into(),
		),
		| _ => {},
	}
}

fn modules(keys: &Mapping, audit: &mut Audit) {
	let modules = list(keys, "modules")
		.into_iter()
		.chain(list(keys, "password_providers"))
		.chain(keys.get("spam_checker").filter(|v| !v.is_null()));

	for module in modules {
		let name = module
			.get("module")
			.and_then(Value::as_str)
			.unwrap_or("<unnamed>");

		audit
			.warnings
			.push(if name.contains("ldap_auth_provider") {
				format!(
					"LDAP logins ({name}): Synapse holds no password for LDAP users. Set \
					 tuwunel's [global.ldap] (--translate-synapse-config writes it) and they \
					 log in with the same localpart"
				)
			} else {
				format!(
					"module {name} isn't carried over: tuwunel runs no Synapse modules (spam \
					 checkers, auth providers, third-party rules)"
				)
			});
	}
}

fn logins(keys: &Mapping, audit: &mut Audit) {
	let on = |key: &str, default: bool| {
		keys.get(key)
			.filter(|v| v.is_mapping())
			.is_some_and(|v| {
				v.get("enabled")
					.and_then(Value::as_bool)
					.unwrap_or(default)
			})
	};

	for (key, what) in [("saml2_config", "SAML"), ("cas_config", "CAS")] {
		if on(key, key == "saml2_config") {
			audit.warnings.push(format!(
				"{key}: tuwunel has no {what} login, so users who logged in with it need a \
				 password, LDAP or an OIDC provider with the same localparts"
			));
		}
	}

	if on("jwt_config", false) {
		audit.warnings.push(
			"jwt_config: Synapse accepted JWT logins; configure tuwunel's [global.jwt] to match"
				.into(),
		);
	}
}

fn federation(keys: &Mapping, audit: &mut Audit) {
	if keys
		.get("serve_server_wellknown")
		.and_then(Value::as_bool)
		== Some(true)
	{
		audit.warnings.push(
			"serve_server_wellknown: Synapse answered /.well-known/matrix/server itself. Set \
			 tuwunel's [global.well_known] server (--translate-synapse-config writes it), or \
			 other servers lose the delegation once their cached copy expires, a day or two \
			 after the cutover"
				.into(),
		);
	}

	if let Some(allowed) = keys
		.get("federation_domain_whitelist")
		.and_then(Value::as_sequence)
	{
		audit.warnings.push(format!(
			"federation_domain_whitelist allows {} servers only; tuwunel federates with every \
			 server unless allowed_remote_server_names_experimental is set \
			 (--translate-synapse-config writes it)",
			allowed.len()
		));
	}

	if let Some(trusted) = keys
		.get("trusted_key_servers")
		.and_then(Value::as_sequence)
	{
		let names = names(&trusted.iter().collect::<Vec<_>>(), "server_name");
		if names != "matrix.org" {
			audit.warnings.push(format!(
				"trusted_key_servers is [{names}], but tuwunel's trusted_servers defaults to \
				 [\"matrix.org\"]; set it to the same list"
			));
		}
	}

	for listener in list(keys, "listeners") {
		if listener.get("tls").and_then(Value::as_bool) == Some(true) {
			let port = listener
				.get("port")
				.and_then(Value::as_u64)
				.unwrap_or(0);
			audit.warnings.push(format!(
				"Synapse terminated TLS itself on port {port}; give tuwunel [global.tls] or a \
				 reverse proxy on that port"
			));
		}
	}
}

fn history(keys: &Mapping, audit: &mut Audit) {
	let enabled = |key: &str, flag: &str| {
		keys.get(key)
			.and_then(|v| v.get(flag))
			.and_then(Value::as_bool)
			== Some(true)
	};

	if enabled("retention", "enabled") {
		audit.warnings.push(
			"retention is enabled: tuwunel never purges history by retention policy, so \
			 imported rooms keep every event"
				.into(),
		);
	}

	if keys
		.get("media_retention")
		.is_some_and(Value::is_mapping)
	{
		audit
			.warnings
			.push("media_retention: tuwunel doesn't purge old media".into());
	}

	if enabled("email", "enable_notifs") {
		audit.warnings.push(
			"email.enable_notifs: email pushers import only with tuwunel's [global.smtp] set and \
			 the address on the account; the report names any left out"
				.into(),
		);
	}
}

fn list<'a>(keys: &'a Mapping, key: &str) -> Vec<&'a Value> {
	keys.get(key)
		.and_then(Value::as_sequence)
		.map(|items| items.iter().collect())
		.unwrap_or_default()
}

/// Each item's `field`, joined, for a message.
fn names(items: &[&Value], field: &str) -> String {
	items
		.iter()
		.map(|item| {
			item.get(field)
				.and_then(Value::as_str)
				.unwrap_or("?")
		})
		.collect::<Vec<_>>()
		.join(", ")
}

#[cfg(test)]
mod tests;
