use std::{borrow::Cow, future::ready, time::Duration};

use ruma::{device_id, user_id};
use tuwunel_core::{Result, config::Figment};

use super::{REFRESH_TOKEN_PREFIX, RefreshToken, refresh_token_key};
use crate::test_utils::fixture;

#[test]
fn refresh_token_key_prefixes_only_foreign_tokens() {
	assert!(matches!(refresh_token_key("refresh_abc"), Cow::Borrowed("refresh_abc")));
	assert_eq!(refresh_token_key("syr_abc"), "refresh_syr_abc");
	assert_eq!(refresh_token_key("mar_abc"), "refresh_mar_abc");
}

#[tokio::test]
async fn imported_refresh_tokens_refresh_but_never_authenticate() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let users = &fixture.services.users;
	let user_id = user_id!("@imported:localhost");
	users.create(user_id, None, None).await?;

	let sessions = [
		(
			device_id!("SYNAPSE"),
			"syt_aW1wb3J0ZWQ_GdNsBwuRdyHKJjxgPqwb_1pyHLm",
			"syr_aW1wb3J0ZWQ_QFbmRtrTtpCQdwmfZbPz_3LvBXa",
		),
		(
			device_id!("MASCOMPAT"),
			"mct_LwBTsOKWfFbJ8Yi2XgRmNHq3zPdAu1_3TuV4k",
			"mcr_HYrsQ6vRvN0gHxuFh1JkDpMTWcIa8L_0zzX9e",
		),
		(
			device_id!("MASOAUTH"),
			"mat_8EdqIrnGJ2c3VwPRhlLmBY6sUtNKxo_2n0RQP",
			"mar_KfSAy9OeTJ1QbZwGdnu4XV7MrkLpHc_1Y0qSb",
		),
	];

	for (device_id, access, refresh) in sessions {
		let expires_in = Some(Duration::from_hours(1));
		users
			.create_device(
				user_id,
				Some(device_id),
				(Some(access), expires_in),
				Some(&refresh_token_key(refresh)),
				None,
				None,
			)
			.await?;

		let (owner, device, _) = users.find_from_access_token(access).await?;
		assert_eq!((&*owner, &*device), (user_id, device_id));

		users
			.find_from_access_token(refresh)
			.await
			.expect_err("a bare imported refresh token is no bearer token");
		users
			.find_from_access_token(&refresh_token_key(refresh))
			.await
			.expect_err("a stored imported refresh token is no bearer token");

		let as_refresh = users.classify_refresh_token(access).await;
		assert!(matches!(as_refresh, RefreshToken::Unknown), "{access} refreshed");

		let seen = users.classify_refresh_token(refresh).await;
		assert!(matches!(seen, RefreshToken::Current { .. }), "{refresh} not current");

		let (new_access, new_expires_in) = users.generate_access_token(true);
		let rotated = users
			.rotate_refresh_token(&seen, refresh, (&new_access, new_expires_in), ready(Ok(())))
			.await?;

		assert!(rotated.starts_with(REFRESH_TOKEN_PREFIX), "{rotated}");
		users.find_from_access_token(&new_access).await?;
		users
			.find_from_access_token(&rotated)
			.await
			.expect_err("a rotated refresh token is no bearer token");

		let replayed = users.classify_refresh_token(refresh).await;
		assert!(matches!(replayed, RefreshToken::Replayed { .. }), "{refresh} not spent");
	}

	Ok(())
}
