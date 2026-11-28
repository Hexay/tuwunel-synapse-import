use std::path::Path;

use super::SynapseConfig;

fn config(extra: &str) -> SynapseConfig {
	let yaml = format!("server_name: example.com\nsigning_key_path: keys/signing.key\n{extra}");

	SynapseConfig::parse(&yaml, Path::new("/etc/synapse/homeserver.yaml"))
		.expect("a valid config")
}

#[test]
fn relative_paths_are_kept_as_written() {
	let config = config("app_service_config_files: [bridge.yaml, /abs/other.yaml]\n");
	assert_eq!(config.signing_key_path, Path::new("keys/signing.key"));
	assert_eq!(config.media_store_path, Path::new("media_store"));
	assert_eq!(config.app_service_config_files, [
		Path::new("bridge.yaml"),
		Path::new("/abs/other.yaml")
	]);
}

#[test]
fn legacy_oidc_config_is_off_unless_enabled() {
	let provider = "oidc_config:\n  issuer: https://idp.example/\n";
	assert!(config(provider).oidc_provider("oidc").is_none());

	let enabled = config(&format!("{provider}  enabled: true\n"));
	let found = enabled
		.oidc_provider("oidc")
		.expect("the legacy provider");
	assert_eq!(found.issuer, "https://idp.example/");
}

#[test]
fn listed_providers_match_by_idp_id() {
	let config = config(
		"oidc_providers:\n  - idp_id: google\n    issuer: https://accounts.google.com/\n  - \
		 idp_id: retired\n    issuer: https://retired.example/\n    enabled: false\n  - issuer: \
		 https://default.example/\n",
	);

	let google = config
		.oidc_provider("oidc-google")
		.expect("google");
	assert_eq!(google.issuer, "https://accounts.google.com/");
	assert!(config.oidc_provider("google").is_none());
	assert!(config.oidc_provider("oidc-retired").is_none());

	let default = config
		.oidc_provider("oidc")
		.expect("the provider without idp_id");
	assert_eq!(default.issuer, "https://default.example/");
}

#[test]
fn delegation_to_mas_in_either_form() {
	assert!(!config("").delegates_auth());
	assert!(config("matrix_authentication_service:\n  enabled: true\n").delegates_auth());
	assert!(!config("matrix_authentication_service:\n  enabled: false\n").delegates_auth());
	assert!(config("experimental_features:\n  msc3861:\n    enabled: true\n").delegates_auth());
	assert!(!config("experimental_features:\n  msc3861: {}\n").delegates_auth());
}

#[test]
fn approval_is_required_only_with_msc3866_and_its_flag() {
	let msc3866 = |body: &str| config(&format!("experimental_features:\n  msc3866:\n{body}"));
	assert!(!config("").requires_approval());
	assert!(!msc3866("    enabled: true\n").requires_approval());
	assert!(!msc3866("    require_approval_for_new_accounts: true\n").requires_approval());
	assert!(
		msc3866("    enabled: true\n    require_approval_for_new_accounts: true\n")
			.requires_approval()
	);
}

#[test]
fn debug_hides_the_pepper() {
	let config = config("password_config:\n  pepper: secret-pepper\n");
	assert_eq!(config.password_config.pepper.as_deref(), Some("secret-pepper"));
	assert!(!format!("{config:?}").contains("secret-pepper"));
}
