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

/// Prefixes the device's note that its kept predecessor is unconfirmed; it
/// shares the spent tokens' map and value shape, and no token key starts so.
const UNCONFIRMED: &[u8] = b"\xFFunconfirmed\xFF";

pub(super) fn unconfirmed_key(user_id: &UserId, device_id: &DeviceId) -> Vec<u8> {
	[UNCONFIRMED, user_id.as_bytes(), b"\xFF", device_id.as_bytes()].concat()
}

/// Keeps `predecessor`, a stored refresh token key, exchangeable for the
/// device's current refresh token until that one rotates, or until the device
/// makes a request with an access token other than `predecessor_access`, the
/// one issued with the predecessor (`confirm_refresh_successor`).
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
	predecessor_access: Option<&str>,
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

	let unconfirmed = (user_id, device_id, predecessor_access.unwrap_or(""), KEPT_PREDECESSOR);
	txn.raw_put(
		&self.db.spentrefresh_userdeviceid,
		unconfirmed_key(user_id, device_id),
		unconfirmed,
	);
	txn.execute();

	Ok(())
}

/// Called on each request authenticated by a device's access token: one other
/// than its kept predecessor's own means the client has the successor, and the
/// predecessor is forgotten, so presenting it again is refused, as on Synapse.
#[implement(super::super::Service)]
pub async fn confirm_refresh_successor(
	&self,
	user_id: &UserId,
	device_id: &DeviceId,
	access_token: &str,
) {
	let key = unconfirmed_key(user_id, device_id);
	let predecessor_access = async || {
		self.db
			.spentrefresh_userdeviceid
			.get(&key)
			.await
			.deserialized::<(Ignore, Ignore, String, Ignore)>()
			.map(|(_, _, access, _)| access)
	};

	if predecessor_access()
		.await
		.ok()
		.is_none_or(|access| access == access_token)
	{
		return;
	}

	let _lock = self.lock_device(user_id, device_id).await;
	if predecessor_access().await.is_err() {
		return;
	}

	let mut txn = self.services.db.txn();
	self.forget_spent_refresh_token(user_id, device_id, &mut txn)
		.await;

	txn.execute();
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
