//! A device's session as Synapse has it now: created, or on a device already
//! here (a resume, or a delta whose prune cleared its tokens), given again.

use std::time::Duration;

use ruma::{DeviceId, MilliSecondsSinceUnixEpoch, UserId};
use tuwunel_core::Result;
use tuwunel_service::{
	Services,
	users::device::{TOKEN_LENGTH, refresh_token_key},
};

use super::{Predecessor, Token, last_seen};
use crate::source::Row;

type Access<'a> = (Option<&'a str>, Option<Duration>);

/// Opens the session on its newest tokens. A refresh Synapse hasn't seen used
/// first opens it on the tokens that refresh replaced, so tuwunel keeps the
/// older access token too, and its refresh token stays exchangeable.
pub(super) async fn open(
	services: &Services,
	row: &Row,
	user_id: &UserId,
	device_id: &DeviceId,
	token: Option<&Token>,
) -> Result {
	let access = token
		.map_or((None, None), |token| access_with_expiry(&token.token, token.valid_until_ms));

	let refresh = token
		.and_then(|token| token.refresh.as_deref())
		.map(refresh_token_key);

	let predecessor = token
		.and_then(|token| token.predecessor.as_ref())
		.filter(|predecessor| refresh.is_some() && !predecessor.refresh.is_empty());

	if let Some(earlier) = predecessor.and_then(earlier_access) {
		open_with(services, row, user_id, device_id, earlier, None).await?;
	}

	open_with(services, row, user_id, device_id, access, refresh.as_deref()).await?;

	match predecessor {
		| Some(predecessor) =>
			services
				.users
				.keep_predecessor_refresh_token(
					user_id,
					device_id,
					&refresh_token_key(&predecessor.refresh),
					earlier_access(predecessor).and_then(|(token, _)| token),
				)
				.await,
		| None => Ok(()),
	}
}

async fn open_with(
	services: &Services,
	row: &Row,
	user_id: &UserId,
	device_id: &DeviceId,
	access: Access<'_>,
	refresh: Option<&str>,
) -> Result {
	let display_name: Option<String> = row.get(2);
	if !services
		.users
		.device_exists(user_id, device_id)
		.await
	{
		services
			.users
			.create_device(
				user_id,
				Some(device_id),
				access,
				refresh,
				display_name.as_deref(),
				last_seen::ip(row),
			)
			.await?;

		return Ok(());
	}

	if let Some(name) = &display_name {
		services
			.users
			.rename_device(user_id, device_id, name)
			.await?;
	}

	match access {
		| (Some(access), expires_in) =>
			services
				.users
				.set_access_token(user_id, device_id, access, expires_in, refresh)
				.await,
		| (None, _) => Ok(()),
	}
}

/// The replaced access token, if Synapse still has one tuwunel accepts.
fn earlier_access(predecessor: &Predecessor) -> Option<Access<'_>> {
	predecessor
		.token
		.as_deref()
		.filter(|token| token.len() >= TOKEN_LENGTH)
		.map(|token| access_with_expiry(token, predecessor.valid_until_ms))
}

fn access_with_expiry(token: &str, valid_until_ms: Option<i64>) -> Access<'_> {
	(Some(token), valid_until_ms.map(expires_in))
}

/// An expired token still imports; it just fails as it would have on Synapse.
fn expires_in(valid_until_ms: i64) -> Duration {
	let now: i64 = MilliSecondsSinceUnixEpoch::now().get().into();

	Duration::from_millis(
		valid_until_ms
			.saturating_sub(now)
			.max(0)
			.unsigned_abs(),
	)
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use ruma::MilliSecondsSinceUnixEpoch;

	use super::expires_in;

	#[test]
	fn expired_tokens_expire_at_once() {
		assert_eq!(expires_in(0), Duration::ZERO);
		assert_eq!(expires_in(i64::MIN), Duration::ZERO);
	}

	#[test]
	fn live_tokens_keep_their_remaining_lifetime() {
		let now: i64 = MilliSecondsSinceUnixEpoch::now().get().into();
		let left = expires_in(now.saturating_add(60_000));
		assert!(left <= Duration::from_mins(1));
		assert!(left > Duration::from_secs(50));
		assert!(expires_in(i64::MAX) > Duration::from_mins(1));
	}
}
