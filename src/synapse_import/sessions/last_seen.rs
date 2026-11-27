//! When and from where Synapse last saw each device, in place of the import's
//! own time. Synapse copies `user_ips` into `devices` only now and then, so
//! the newest sighting may be in either.

use std::net::IpAddr;

use ruma::{DeviceId, MilliSecondsSinceUnixEpoch, UInt, UserId};
use tuwunel_core::{Result, err};
use tuwunel_service::Services;

use crate::source::Row;

/// Devices with the columns [`import`] and [`ip`] read: user, device, display
/// name, last-seen address, last-seen time. Hidden devices are Synapse's
/// records of cross-signing keys, not sessions.
pub(super) const DEVICES: &str =
	"SELECT user_id, device_id, display_name, CASE WHEN seen_at >= coalesce(last_seen, 0) THEN \
	 seen_ip ELSE coalesce(ip, seen_ip) END, CASE WHEN seen_at >= coalesce(last_seen, 0) THEN \
	 seen_at ELSE last_seen END FROM (SELECT d.user_id, d.device_id, d.display_name, d.ip, \
	 d.last_seen, (SELECT i.ip FROM user_ips i WHERE i.user_id = d.user_id AND i.device_id = \
	 d.device_id ORDER BY i.last_seen DESC LIMIT 1) AS seen_ip, (SELECT max(i.last_seen) FROM \
	 user_ips i WHERE i.user_id = d.user_id AND i.device_id = d.device_id) AS seen_at FROM \
	 devices d WHERE NOT coalesce(d.hidden, false)) d ORDER BY user_id, device_id";

/// A device Synapse never saw keeps the import's time.
pub(super) async fn import(
	services: &Services,
	row: &Row,
	user_id: &UserId,
	device_id: &DeviceId,
) -> Result {
	let Some(last_seen) = row.get::<_, Option<i64>>(4) else {
		return Ok(());
	};

	let last_seen = UInt::try_from(last_seen)
		.map(MilliSecondsSinceUnixEpoch)
		.map_err(|e| err!("invalid time {last_seen}: {e}"))?;

	services
		.users
		.update_device_last_seen(user_id, device_id, ip(row), Some(last_seen))
		.await
}

pub(super) fn ip(row: &Row) -> Option<IpAddr> {
	row.get::<_, Option<&str>>(3)
		.and_then(|ip| ip.parse().ok())
}
