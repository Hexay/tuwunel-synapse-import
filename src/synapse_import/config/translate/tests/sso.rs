use super::translated;

#[test]
fn a_second_provider_with_the_same_issuer_is_refused() {
	let (text, table) = translated(
		"oidc_providers:\n  - idp_id: staff\n    issuer: https://kc/realms/r\n  - idp_id: \
		 guests\n    issuer: https://kc/realms/r\n    user_mapping_provider:\n      config:\n        \
		 subject_template: '{{ user.preferred_username }}'\n  - idp_id: other\n    issuer: \
		 https://other/\n",
	);
	let providers = table["global"]["identity_provider"]
		.as_array()
		.expect("one entry per issuer");
	let issuers: Vec<_> = providers
		.iter()
		.map(|provider| provider["issuer_url"].as_str())
		.collect();
	assert_eq!(issuers, [Some("https://kc/realms/r"), Some("https://other/")], "{text}");
	assert!(providers[0].get("subject_claim").is_none(), "the first keeps sub: {text}");
	assert!(
		text.contains(
			"REFUSED OIDC provider guests: its issuer https://kc/realms/r is also staff's"
		),
		"{text}"
	);
}
