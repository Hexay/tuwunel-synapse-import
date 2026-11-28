//! Refresh tokens another server issued, kept the way that server honours
//! them: Synapse's predecessor of an unconfirmed refresh, and the bare tokens
//! imports wrote before [`refresh_token_key`].

use futures::StreamExt;
use ruma::{DeviceId, OwnedDeviceId, OwnedUserId, UserId};
use tuwunel_core::{
	Result, implement,
	utils::{ReadyExt, stream::TryIgnore},
};
use tuwunel_database::{Deserialized, Ignore};

use super::{REFRESH_TOKEN_PREFIX, refresh_token_key};

/// The `spent_at` of a predecessor kept by
/// [`keep_predecessor_refresh_token`](super::super::Service::keep_predecessor_refresh_token),
/// which classifies inside the grace window whatever its length.
pub(super) const KEPT_PREDECESSOR: u64 = u64::MAX;

/// Keeps `predecessor`, a stored refresh token key, exchangeable for the
/// device's current refresh token until that one rotates.
///
/// Synapse honours the token a refresh replaced until the client uses what the
/// refresh issued, so a client whose refresh response was lost can retry with
/// it. It becomes the device's spent token, as one double-submitted would.
#[implement(super::super::Service)]
pub async fn keep_predecessor_refresh_token(
	&self,
	user_id: &UserId,
	device_id: &DeviceId,
	predecessor: &str,
) -> Result {
	debug_assert!(predecessor.starts_with(REFRESH_TOKEN_PREFIX), "predecessor missing prefix");

	let _lock = self.lock_device(user_id, device_id).await;
	let userdeviceid = (user_id, device_id);
	let current: String = self
		.db
		.userdeviceid_refresh
		.qry(&userdeviceid)
		.await
		.deserialized()?;

	let mut txn = self.services.db.txn();
	self.forget_spent_refresh_token(user_id, device_id, &mut txn)
		.await;

	let value = (user_id, device_id, current.as_str(), KEPT_PREDECESSOR);
	txn.raw_put(&self.db.spentrefresh_userdeviceid, predecessor, value);
	txn.put_raw(&self.db.userdeviceid_spentrefresh, userdeviceid, predecessor);
	txn.execute();

	Ok(())
}

/// Moves each device's bare foreign refresh token (`syr_`, `mcr_`, `mar_`)
/// under its [`refresh_token_key`], returning how many moved.
///
/// Until moved, the token is refused for refreshing and accepted as an access
/// token. A spent token is only retained for reuse detection, so a bare one is
/// forgotten.
#[implement(super::super::Service)]
pub async fn prefix_foreign_refresh_tokens(&self) -> Result<usize> {
	let bare: Vec<(OwnedUserId, OwnedDeviceId, String)> = self
		.db
		.userdeviceid_refresh
		.stream()
		.ignore_err()
		.ready_filter_map(|((user_id, device_id), token): ((&UserId, &DeviceId), &str)| {
			(!token.starts_with(REFRESH_TOKEN_PREFIX))
				.then(|| (user_id.to_owned(), device_id.to_owned(), token.to_owned()))
		})
		.collect()
		.await;

	for (user_id, device_id, token) in &bare {
		let _lock = self.lock_device(user_id, device_id).await;
		let userdeviceid = (user_id, device_id);
		let owner = self
			.db
			.token_userdeviceid
			.get(token)
			.await
			.deserialized::<(Ignore, Ignore, Option<u64>)>();

		let mut txn = self.services.db.txn();
		let key = refresh_token_key(token);
		if let Ok((_, _, expires_at)) = owner {
			txn.raw_put(&self.db.token_userdeviceid, &*key, (user_id, device_id, expires_at));
		}

		txn.del_raw(&self.db.token_userdeviceid, token);
		txn.put_raw(&self.db.userdeviceid_refresh, userdeviceid, &*key);

		let spent: Option<String> = self
			.db
			.userdeviceid_spentrefresh
			.qry(&userdeviceid)
			.await
			.deserialized()
			.ok();

		if spent.is_some_and(|spent| !spent.starts_with(REFRESH_TOKEN_PREFIX)) {
			self.forget_spent_refresh_token(user_id, device_id, &mut txn)
				.await;
		}

		txn.execute();
	}

	Ok(bare.len())
}
