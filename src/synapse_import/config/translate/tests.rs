use serde_yaml::Mapping;
use toml::{Table, Value};

use super::translate;

mod limits;
mod sso;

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
fn the_pepper_goes_where_official_tuwunel_reads_it() {
	let (text, table) = translated("password_config:\n  pepper: secret-pepper\n");
	let authentication = &table["global"]["authentication"];
	assert_eq!(
		authentication["imported_bcrypt_pepper"].as_str(),
		Some("secret-pepper"),
		"{text}"
	);
	assert!(
		table["global"]
			.get("imported_bcrypt_pepper")
			.is_none(),
		"{text}"
	);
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

#[test]
fn jinja_mappings_translate_when_they_read_one_claim() {
	let (text, table) = translated(
		"oidc_providers:\n  - idp_id: github\n    idp_brand: github\n    issuer: https://gh/\n    \
		 user_mapping_provider:\n      config:\n        subject_template: '{{ user.id }}'\n        \
		 localpart_template: '{{ user.login | lower }}'\n        display_name_template: '{{ \
		 user.name }}'\n  - idp_id: corp\n    issuer: https://corp/\n    user_mapping_provider:\n      \
		 config:\n        subject_template: 'corp-{{ user.sub }}'\n        localpart_template: '{{ \
		 user.email.split(\"@\")[0] }}'\n        confirm_localpart: true\n  - idp_id: custom\n    \
		 issuer: https://custom/\n    user_mapping_provider:\n      module: my.Mapper\n\
		 templates:\n  custom_template_directory: /t\nsso:\n  client_whitelist: [https://x/]\n",
	);
	let providers = table["global"]["identity_provider"]
		.as_array()
		.expect("three providers");
	assert_eq!(providers[0]["subject_claim"].as_str(), Some("id"));
	assert_eq!(
		providers[0]["userid_claims"]
			.as_array()
			.map(Vec::len),
		Some(1)
	);
	assert!(providers[1].get("subject_claim").is_none());
	assert!(providers[1].get("userid_claims").is_none());
	assert!(text.contains("# REFUSED subject_template \"corp-{{ user.sub }}\""), "{text}");
	assert!(text.contains("localpart_template \"{{ user.email"), "{text}");
	assert!(text.contains("confirm_localpart true has no equivalent"), "{text}");
	assert!(
		text.contains("display_name_template \"{{ user.name }}\" not translated"),
		"{text}"
	);
	assert!(text.contains("# REFUSED user_mapping_provider module my.Mapper"), "{text}");
	assert!(text.contains("custom_template_directory /t"), "{text}");
	assert!(text.contains("sso.client_whitelist"), "{text}");
	assert!(!text.contains("not translated: templates"), "{text}");
}

#[test]
fn synapses_s3_provider_becomes_the_synapse_media_provider() {
	let (text, table) = translated(
		"media_storage_providers:\n  - module: s3_storage_provider.S3StorageProviderBackend\n    \
		 store_local: true\n    config:\n      bucket: media\n      endpoint_url: \
		 http://s3:9000\n      access_key_id: k\n      secret_access_key: s\n      prefix: \
		 synapse/\n  - module: other.Provider\n",
	);
	let s3 = &table["global"]["storage_provider"]["synapse_media"]["s3"];
	assert_eq!(s3["bucket"].as_str(), Some("media"));
	assert_eq!(s3["endpoint"].as_str(), Some("http://s3:9000"));
	assert_eq!(s3["key"].as_str(), Some("k"));
	assert_eq!(s3["secret"].as_str(), Some("s"));
	assert_eq!(s3["base_path"].as_str(), Some("synapse"));
	assert_eq!(s3["use_https"].as_bool(), Some(false));
	assert!(
		table["global"]
			.get("media_storage_providers")
			.is_none()
	);
	assert!(text.contains("other.Provider not translated"), "{text}");
}

#[test]
fn s3_customer_keys_become_base64_and_the_rest_is_noted() {
	let provider = |extra: &str| {
		format!(
			"media_storage_providers:\n  - module: s3_storage_provider.S3StorageProviderBackend\n    \
			 config:\n      bucket: media\n      endpoint_url: https://s3:9000\n{extra}"
		)
	};
	let (text, table) = translated(&provider(
		"      sse_customer_key: 0123456789abcdef0123456789abcdef\n      storage_class: \
		 STANDARD_IA\n      threadpool_size: 8\n",
	));
	let s3 = &table["global"]["storage_provider"]["synapse_media"]["s3"];
	assert_eq!(s3["kms"].as_str(), Some("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY="));
	assert!(s3.get("use_https").is_none(), "{text}");
	assert!(text.contains("storage_class STANDARD_IA has no equivalent"), "{text}");
	assert!(text.contains("threadpool_size 8 has no equivalent"), "{text}");

	for extra in [
		"      sse_customer_key: short\n",
		"      sse_customer_key: 0123456789abcdef0123456789abcdef\n      sse_customer_algo: \
		 aws:kms\n",
	] {
		let (text, table) = translated(&provider(extra));
		let s3 = &table["global"]["storage_provider"]["synapse_media"]["s3"];
		assert!(s3.get("kms").is_none(), "{text}");
		assert!(text.contains("# REFUSED sse_customer_key"), "{text}");
	}
}

#[test]
fn appservices_are_noted_and_x_forwarded_sets_the_ip_source() {
	let (text, table) = translated(
		"app_service_config_files: [/data/bridge.yaml]\nlisteners:\n  - port: 8008\n    \
		 bind_addresses: ['::1']\n    x_forwarded: true\n    resources: [{names: [client]}]\n",
	);
	assert!(text.contains("app_service_config_files (/data/bridge.yaml): the import carries"));
	assert!(table["global"].get("appservice").is_none());
	assert_eq!(global(&table, "ip_source").as_str(), Some("rightmost_x_forwarded_for"));

	let (_, table) =
		translated("listeners:\n  - port: 8008\n    resources: [{names: [client]}]\n");
	assert!(table["global"].get("ip_source").is_none());
}

#[test]
fn attribute_requirements_stop_registration() {
	let (text, table) = translated(
		"oidc_providers:\n  - idp_id: corp\n    issuer: https://corp/\n    \
		 attribute_requirements:\n      - {attribute: groups, value: matrix-users}\n  - idp_id: \
		 open\n    issuer: https://open/\n",
	);
	let providers = table["global"]["identity_provider"]
		.as_array()
		.expect("two providers");
	assert_eq!(providers[0]["registration"].as_bool(), Some(false), "{text}");
	assert!(providers[1].get("registration").is_none(), "{text}");
	assert!(
		text.contains("# REFUSED attribute_requirements [{\"attribute\":\"groups\""),
		"{text}"
	);
}

#[test]
fn x_forwarded_on_some_listeners_only_trusts_no_header() {
	let (text, table) =
		translated(
			"listeners:\n  - port: 8008\n    bind_addresses: ['127.0.0.1']\n    x_forwarded: \
			 true\n    resources: [{names: [client]}]\n  - port: 8448\n    bind_addresses: \
			 ['0.0.0.0']\n    resources: [{names: [federation]}]\n",
		);
	assert!(table["global"].get("ip_source").is_none(), "{text}");
	assert!(text.contains("x_forwarded is set on port(s) [8008] but not [8448]"), "{text}");
}
