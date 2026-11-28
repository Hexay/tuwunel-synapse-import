//! A device's session as Synapse has it now: created, or on a device already
//! here (a resume, or a delta whose prune cleared its tokens), given again.

use std::time::Duration;

use ruma::{DeviceId, MilliSecondsSinceUnixEpoch, UserId};
use tuwunel_core::Result;
use tuwunel_service::{Services, users::device::refresh_token_key};

use super::{Token, last_seen};
use crate::source::Row;

pub(super) async fn open(
	services: &Services,
	row: &Row,
	user_id: &UserId,
	device_id: &DeviceId,
	token: Option<&Token>,
) -> Result {
	let display_name: Option<String> = row.get(2);
	let access = token.map_or((None, None), |token| {
		(Some(token.token.as_str()), token.valid_until_ms.map(expires_in))
	});

	let refresh = token
		.and_then(|token| token.refresh.as_deref())
		.map(refresh_token_key);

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
				refresh.as_deref(),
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
				.set_access_token(user_id, device_id, access, expires_in, refresh.as_deref())
				.await,
		| (None, _) => Ok(()),
	}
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
