use std::{borrow::Cow, future::ready, time::Duration};

use ruma::{device_id, user_id};
use tuwunel_core::{Result, config::Figment};

use super::{REFRESH_TOKEN_PREFIX, RefreshToken, refresh_token_key};
use crate::test_utils::fixture;

const HOUR: Option<Duration> = Some(Duration::from_hours(1));

/// Synapse mid-rotation: a refresh issued A2/R2, which the client never used.
/// With no grace window, R1 is a reuse until it is kept, then exchanges for
/// R2 until R2 itself rotates.
#[tokio::test]
async fn kept_predecessor_refreshes_until_its_successor_rotates() -> Result {
	let config = Figment::new().merge(("authentication.refresh_token.reuse_grace", 0));
	let Some(fixture) = fixture(config).await? else {
		return Ok(());
	};

	let users = &fixture.services.users;
	let user_id = user_id!("@rotating:localhost");
	let device_id = device_id!("MIDROTATE");
	let (r1, r2) = (
		"syr_cm90YXRpbmc_PredecessorToken_1abcde",
		"syr_cm90YXRpbmc_SuccessorToken_2abcdef",
	);
	users.create(user_id, None, None).await?;
	users
		.create_device(
			user_id,
			Some(device_id),
			(Some("syt_cm90YXRpbmc_PredecessorAccess_1abc"), HOUR),
			Some(&refresh_token_key(r1)),
			None,
			None,
		)
		.await?;
	users
		.set_access_token(
			user_id,
			device_id,
			"syt_cm90YXRpbmc_SuccessorAccess_2abcd",
			HOUR,
			Some(&refresh_token_key(r2)),
		)
		.await?;

	let spent = users.classify_refresh_token(r1).await;
	assert!(spent.reused(), "without the grace window, a replaced token is a reuse");

	users
		.keep_predecessor_refresh_token(
			user_id,
			device_id,
			&refresh_token_key(r1),
			Some("syt_cm90YXRpbmc_PredecessorAccess_1abc"),
		)
		.await?;

	let kept = users.classify_refresh_token(r1).await;
	assert!(kept.exchangeable() && !kept.reused(), "the kept predecessor isn't exchangeable");

	let (access, expires_in) = users.generate_access_token(true);
	let refreshed = users
		.rotate_refresh_token(&kept, r1, (&access, expires_in), ready(Ok(())))
		.await?;

	assert_eq!(
		refreshed,
		refresh_token_key(r2),
		"the predecessor didn't hand back its successor"
	);
	users.find_from_access_token(&access).await?;

	let current = users.classify_refresh_token(r2).await;
	let (access, expires_in) = users.generate_access_token(true);
	users
		.rotate_refresh_token(&current, r2, (&access, expires_in), ready(Ok(())))
		.await?;

	let after = users.classify_refresh_token(r1).await;
	assert!(matches!(after, RefreshToken::Unknown), "the predecessor outlived its successor");

	Ok(())
}

/// Synapse refuses the predecessor once the client uses the refresh's access
/// token (`has_next_access_token_been_used`); the predecessor's own doesn't
/// count, nor does an exchange through the predecessor alone.
#[tokio::test]
async fn kept_predecessor_ends_when_its_successor_is_used() -> Result {
	let config = Figment::new().merge(("authentication.refresh_token.reuse_grace", 0));
	let Some(fixture) = fixture(config).await? else {
		return Ok(());
	};

	let users = &fixture.services.users;
	let user_id = user_id!("@confirming:localhost");
	let device_id = device_id!("CONFIRMING");
	let (a1, a2) =
		("syt_Y29uZmlybQ_PredecessorAccess_1abc", "syt_Y29uZmlybQ_SuccessorAccess_2abcd");
	let r1 = "syr_Y29uZmlybQ_PredecessorToken_1abcde";
	let r2 = "syr_Y29uZmlybQ_SuccessorToken_2abcdef";
	users.create(user_id, None, None).await?;
	users
		.create_device(
			user_id,
			Some(device_id),
			(Some(a1), HOUR),
			Some(&refresh_token_key(r1)),
			None,
			None,
		)
		.await?;
	users
		.set_access_token(user_id, device_id, a2, HOUR, Some(&refresh_token_key(r2)))
		.await?;
	users
		.keep_predecessor_refresh_token(user_id, device_id, &refresh_token_key(r1), Some(a1))
		.await?;

	users
		.confirm_refresh_successor(user_id, device_id, a1)
		.await;
	let kept = users.classify_refresh_token(r1).await;
	assert!(
		kept.exchangeable(),
		"the predecessor's own access token confirmed its successor"
	);

	let (a3, expires_in) = users.generate_access_token(true);
	let refreshed = users
		.rotate_refresh_token(&kept, r1, (&a3, expires_in), ready(Ok(())))
		.await?;
	assert_eq!(refreshed, refresh_token_key(r2));
	let again = users.classify_refresh_token(r1).await;
	assert!(again.exchangeable(), "an exchange through the predecessor alone ended it");

	users
		.confirm_refresh_successor(user_id, device_id, &a3)
		.await;
	let after = users.classify_refresh_token(r1).await;
	assert!(
		matches!(after, RefreshToken::Unknown),
		"the predecessor outlived its successor's use"
	);
	assert!(
		users
			.classify_refresh_token(r2)
			.await
			.exchangeable(),
		"the successor stopped refreshing"
	);

	Ok(())
}

/// What imports wrote before `refresh_token_key`: the bare token as stored key.
#[tokio::test]
async fn bare_foreign_refresh_tokens_move_under_their_key() -> Result {
	let Some(fixture) = fixture(Figment::new()).await? else {
		return Ok(());
	};

	let users = &fixture.services.users;
	let user_id = user_id!("@prerebase:localhost");
	let device_id = device_id!("PREREBASE");
	let bare = "syr_cHJlcmViYXNl_BareRefreshToken_3abcd";
	users.create(user_id, None, None).await?;
	users
		.create_device(
			user_id,
			Some(device_id),
			(Some("syt_cHJlcmViYXNl_PreRebaseAccess_3abcd"), HOUR),
			None,
			None,
			None,
		)
		.await?;
	users
		.db
		.token_userdeviceid
		.raw_put(bare, (user_id, device_id, None::<u64>));
	users
		.db
		.userdeviceid_refresh
		.put_raw((user_id, device_id), bare);

	users
		.find_from_access_token(bare)
		.await
		.expect("the bare refresh token works as an access token before the move");
	let before = users.classify_refresh_token(bare).await;
	assert!(
		matches!(before, RefreshToken::Unknown),
		"a bare token refreshed before the move"
	);

	assert_eq!(users.prefix_foreign_refresh_tokens().await?, 1);
	assert_eq!(users.prefix_foreign_refresh_tokens().await?, 0, "a second pass moved more");

	users
		.find_from_access_token(bare)
		.await
		.expect_err("a moved refresh token is no bearer token");
	let after = users.classify_refresh_token(bare).await;
	assert!(matches!(after, RefreshToken::Current { .. }), "the moved token doesn't refresh");

	Ok(())
}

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
