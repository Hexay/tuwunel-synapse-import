use serde_yaml::Mapping;
use toml::{Table, Value};

use super::translate;

fn translated(yaml: &str) -> (String, Table) {
	let keys: Mapping = serde_yaml::from_str(yaml).expect("a yaml map");
	let text = translate(&keys, &["a warning".to_owned()]);
	let table = toml::from_str(&text).unwrap_or_else(|e| panic!("{e}\n{text}"));
	(text, table)
}

fn global<'a>(table: &'a Table, key: &str) -> &'a Value {
	table["global"]
		.get(key)
		.unwrap_or_else(|| panic!("no global.{key} in {table:#?}"))
}

#[test]
fn a_minimal_config_gets_synapse_defaults() {
	let (text, table) = translated("server_name: example.com\nsigning_key_path: /k\n");
	assert_eq!(global(&table, "server_name").as_str(), Some("example.com"));
	assert_eq!(global(&table, "signing_key_path").as_str(), Some("/k"));
	assert_eq!(global(&table, "max_request_size").as_integer(), Some(50 * 1024 * 1024));
	assert_eq!(global(&table, "allow_registration").as_bool(), Some(false));
	assert!(text.contains("# warning: a warning"), "{text}");
}

#[test]
fn listeners_discovery_and_federation_policy() {
	let (_, table) = translated(
		"server_name: example.com\npublic_baseurl: https://matrix.example.com/\n\
		 serve_server_wellknown: true\nlisteners:\n  - port: 8008\n    bind_addresses: ['::1', \
		 127.0.0.1]\n    resources: [{names: [client, federation]}]\n  - port: 9000\n    type: \
		 metrics\nfederation_domain_whitelist: [a.test, b.test]\ntrusted_key_servers: []\n\
		 ip_range_blacklist: [10.0.0.0/8]\npresence:\n  enabled: false\n",
	);
	assert_eq!(global(&table, "port").as_array().map(Vec::len), Some(1));
	assert_eq!(global(&table, "address").as_array().map(Vec::len), Some(2));
	let well_known = table["global"]["well_known"]
		.as_table()
		.expect("well_known");
	assert_eq!(well_known["client"].as_str(), Some("https://matrix.example.com"));
	assert_eq!(well_known["server"].as_str(), Some("example.com:443"));
	let allowed = global(&table, "allowed_remote_server_names_experimental");
	assert_eq!(allowed.as_array().expect("a list")[0].as_str(), Some("^a\\.test$"));
	assert_eq!(
		global(&table, "trusted_servers")
			.as_array()
			.map(Vec::len),
		Some(0)
	);
	assert_eq!(
		global(&table, "ip_range_denylist")
			.as_array()
			.map(Vec::len),
		Some(1)
	);
	assert_eq!(global(&table, "allow_outgoing_presence").as_bool(), Some(false));
}

#[test]
fn server_well_known_is_synapses_m_server() {
	use super::network::server_well_known;

	assert_eq!(server_well_known("example.com"), "example.com:443");
	assert_eq!(server_well_known("example.com:8448"), "example.com:8448");
	assert_eq!(server_well_known("[::1]"), "[::1]:443");
	assert_eq!(server_well_known("[::1]:8448"), "[::1]:8448");

	let (_, table) = translated("server_name: example.com\nserve_server_wellknown: true\n");
	assert_eq!(table["global"]["well_known"]["server"].as_str(), Some("example.com:443"));
}

#[test]
fn a_listener_without_bind_addresses_is_noted() {
	let config = |bind: &str| {
		format!(
			"server_name: example.com\nlisteners:\n  - port: 8008\n{bind}    resources: \
			 [{{names: [client]}}]\n"
		)
	};
	let note = "Synapse listened on every interface";

	let (text, table) = translated(&config(""));
	assert!(text.contains(note), "{text}");
	assert!(table["global"].get("address").is_none());

	let (text, _) = translated(&config("    bind_addresses: ['0.0.0.0']\n"));
	assert!(!text.contains(note), "{text}");
}

#[test]
fn turn_previews_and_uploads() {
	let (text, table) = translated(
		"turn_uris: ['turn:t.example:3478?transport=udp']\nturn_shared_secret: \
		 s\nturn_user_lifetime: 1d\nmax_upload_size: 100M\nurl_preview_enabled: \
		 true\nurl_preview_ip_range_blacklist: [127.0.0.0/8, 10.0.0.0/8]\nip_range_blacklist: \
		 [10.0.0.0/8]\nurl_preview_url_blacklist:\n  - netloc: evil.example\n  - scheme: http\n",
	);
	assert_eq!(global(&table, "turn_secret").as_str(), Some("s"));
	assert_eq!(global(&table, "turn_ttl").as_integer(), Some(86400));
	assert_eq!(global(&table, "max_request_size").as_integer(), Some(100 * 1024 * 1024));
	let allow = global(&table, "url_preview_domain_explicit_allowlist");
	assert_eq!(allow.as_array().expect("a list")[0].as_str(), Some("*"));
	let deny = global(&table, "url_preview_domain_explicit_denylist");
	assert_eq!(deny.as_array().expect("a list")[0].as_str(), Some("evil.example"));
	assert_eq!(
		global(&table, "ip_range_denylist")
			.as_array()
			.map(Vec::len),
		Some(2)
	);
	assert!(text.contains("url_preview_url_blacklist rule not translated"), "{text}");
}

#[test]
fn registration_email_and_logins() {
	let (text, table) = translated(
		"enable_registration: true\nregistration_requires_token: true\nallow_guest_access: \
		 true\nemail:\n  smtp_host: mail.example\n  smtp_port: 465\n  smtp_user: bot@example\n  \
		 smtp_pass: p@ss\n  force_tls: true\n  notif_from: '%(app)s <noreply@example>'\n  \
		 app_name: Example\noidc_providers:\n  - idp_id: google\n    issuer: \
		 https://accounts.google.com/\n    client_id: c\n    client_secret: s\n  - idp_id: old\n    \
		 issuer: https://old/\n    enabled: false\nmodules:\n  - module: \
		 ldap_auth_provider.LdapAuthProviderModule\n    config:\n      uri: ldap://ldap:389\n      \
		 base: ou=users,dc=example\n      attributes: {uid: uid}\nretention:\n  enabled: true\n\
		 enable_metrics: true\n",
	);
	assert_eq!(global(&table, "allow_registration").as_bool(), Some(true));
	assert_eq!(global(&table, "allow_guest_registration").as_bool(), Some(true));
	let smtp = table["global"]["smtp"].as_table().expect("smtp");
	assert_eq!(
		smtp["connection_uri"].as_str(),
		Some("smtps://bot%40example:p%40ss@mail.example:465")
	);
	assert_eq!(smtp["sender"].as_str(), Some("Example <noreply@example>"));
	let providers = table["global"]["identity_provider"]
		.as_array()
		.expect("one entry per enabled provider");
	assert_eq!(providers.len(), 1);
	assert_eq!(providers[0]["brand"].as_str(), Some("google"));
	assert_eq!(providers[0]["issuer_url"].as_str(), Some("https://accounts.google.com/"));
	let ldap = table["global"]["ldap"].as_table().expect("ldap");
	assert_eq!(ldap["base_dn"].as_str(), Some("ou=users,dc=example"));
	assert_eq!(ldap["uid_attribute"].as_str(), Some("uid"));
	assert!(text.contains("retention: tuwunel never purges"), "{text}");
	assert!(text.contains("not translated: enable_metrics"), "{text}");
}
