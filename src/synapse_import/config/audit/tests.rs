use serde_yaml::Mapping;

use super::{Audit, audit};

fn audited(yaml: &str, state_db_given: bool) -> Audit {
	let keys: Mapping = serde_yaml::from_str(yaml).expect("a yaml map");
	audit(&keys, state_db_given)
}

fn has(found: &[String], part: &str) -> bool { found.iter().any(|f| f.contains(part)) }

#[test]
fn a_plain_config_passes_silently() {
	let audit = audited("server_name: example.com\nmedia_storage_providers: []\n", false);
	assert!(audit.refusals.is_empty(), "{:?}", audit.refusals);
	assert!(audit.warnings.is_empty(), "{:?}", audit.warnings);
}

#[test]
fn storage_providers_are_refused() {
	let audit =
		audited(
			"media_storage_providers:\n  - module: \
			 s3_storage_provider.S3StorageProviderBackend\n    store_local: true\n    config: \
			 {bucket: media}\n",
			false,
		);
	assert!(
		has(&audit.refusals, "s3_storage_provider.S3StorageProviderBackend"),
		"{audit:?}"
	);
	assert!(has(&audit.refusals, "media_storage_providers: []"), "{audit:?}");
}

#[test]
fn a_split_state_database_needs_its_own_connection() {
	let split = "databases:\n  basement: {name: psycopg2, data_stores: [main]}\n  state_db: \
	             {name: psycopg2, data_stores: [state]}\n";
	assert!(has(&audited(split, false).refusals, "databases.state_db"));
	assert!(audited(split, true).refusals.is_empty());

	let together = "databases:\n  one: {name: psycopg2, data_stores: [main, state]}\n";
	assert!(audited(together, false).refusals.is_empty());
	assert!(has(&audited(together, true).refusals, "--synapse-state-db was given"));
	assert!(has(&audited("server_name: x\n", true).refusals, "--synapse-state-db was given"));
}

#[test]
fn modules_and_ldap_are_named() {
	let audit = audited(
		"modules:\n  - module: ldap_auth_provider.LdapAuthProviderModule\n  - module: \
		 mjolnir.Module\npassword_providers:\n  - module: rest_auth_provider.RestAuthProvider\n",
		false,
	);
	assert!(has(&audit.warnings, "LDAP logins (ldap_auth_provider.LdapAuthProviderModule)"));
	assert!(has(&audit.warnings, "module mjolnir.Module isn't carried over"));
	assert!(has(&audit.warnings, "module rest_auth_provider.RestAuthProvider"));
}

#[test]
fn saml_on_unless_disabled_cas_and_jwt_off_unless_enabled() {
	let warned = |yaml| audited(yaml, false).warnings;
	assert!(has(&warned("saml2_config:\n  sp_config: {}\n"), "tuwunel has no SAML login"));
	assert!(warned("saml2_config:\n  enabled: false\n").is_empty());
	assert!(warned("cas_config:\n  server_url: https://cas/\n").is_empty());
	assert!(has(&warned("cas_config:\n  enabled: true\n"), "tuwunel has no CAS login"));
	assert!(has(&warned("jwt_config:\n  enabled: true\n"), "[global.jwt]"));
}

#[test]
fn federation_policy_is_flagged() {
	let audit = audited(
		"serve_server_wellknown: true\nfederation_domain_whitelist: [a.test, \
		 b.test]\ntrusted_key_servers: []\nlisteners:\n  - {port: 8448, tls: true}\n  - {port: \
		 8008}\n",
		false,
	);
	assert!(has(&audit.warnings, "/.well-known/matrix/server"));
	assert!(has(&audit.warnings, "allows 2 servers only"));
	assert!(has(&audit.warnings, "trusted_key_servers is []"));
	assert!(has(&audit.warnings, "TLS itself on port 8448"));
	assert_eq!(audit.warnings.len(), 4, "{:?}", audit.warnings);
}

#[test]
fn matrix_org_as_key_server_matches_tuwunel() {
	let audit = audited("trusted_key_servers:\n  - server_name: matrix.org\n", false);
	assert!(audit.warnings.is_empty(), "{:?}", audit.warnings);
}

#[test]
fn purging_and_email_notifications_are_flagged() {
	let audit = audited(
		"retention:\n  enabled: true\nmedia_retention:\n  local_media_lifetime: 90d\nemail:\n  \
		 enable_notifs: true\nenable_media_repo: false\n",
		false,
	);
	assert!(has(&audit.warnings, "retention is enabled"));
	assert!(has(&audit.warnings, "media_retention"));
	assert!(has(&audit.warnings, "email.enable_notifs"));
	assert!(has(&audit.warnings, "enable_media_repo is false"));
}
