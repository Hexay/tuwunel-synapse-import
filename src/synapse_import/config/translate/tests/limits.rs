use super::translated;

#[test]
fn login_limits_map() {
	let (_, table) = translated(
		"rc_login:\n  address: {per_second: 0.5, burst_count: 7}\n  failed_attempts: \
		 {per_second: 2, burst_count: 4}\n",
	);
	let login = &table["global"]["rate_limiting"]["login"];
	assert_eq!(login["address"]["per_second"].as_float(), Some(0.5));
	assert_eq!(login["address"]["burst_count"].as_integer(), Some(7));
	assert_eq!(login["failed"]["per_second"].as_float(), Some(2.0));
	assert!(login.get("account").is_none());
}

#[test]
fn media_create_limits_map_when_whole() {
	let (text, table) = translated("rc_media_create: {per_second: 3, burst_count: 20}\n");
	let media = &table["global"]["media"];
	assert_eq!(media["rc_create_per_second"].as_integer(), Some(3), "{text}");
	assert_eq!(media["rc_create_burst_count"].as_integer(), Some(20), "{text}");
	assert!(!text.contains("rc_media_create"), "{text}");

	let (text, table) = translated("rc_media_create: {per_second: 0.2, burst_count: 5}\n");
	let media = &table["global"]["media"];
	assert!(media.get("rc_create_per_second").is_none(), "{text}");
	assert_eq!(media["rc_create_burst_count"].as_integer(), Some(5), "{text}");
	assert!(text.contains("rc_media_create.per_second 0.2 not translated"), "{text}");
}

#[test]
fn every_other_limiter_is_noted_with_what_tuwunel_has() {
	let (text, _) = translated(
		"rc_message: {per_second: 1}\nrc_joins: {local: {per_second: 0.1}}\nrc_federation: \
		 {window_size: 1000}\nrc_third_party_invite: \
		 {}\nfederation_rr_transactions_per_room_per_second: 50\n",
	);
	for line in [
		"# rc_message {\"per_second\":1} not translated: tuwunel has no limit on sending events",
		"# rc_joins {\"local\":{\"per_second\":0.1}} not translated",
		"# rc_federation {\"window_size\":1000} not translated: tuwunel has no per-origin",
		"# rc_third_party_invite {} not translated",
		"# federation_rr_transactions_per_room_per_second 50 not translated",
	] {
		assert!(text.contains(line), "{line}\n{text}");
	}
	assert!(!text.contains("not translated: rc_"), "{text}");
}
