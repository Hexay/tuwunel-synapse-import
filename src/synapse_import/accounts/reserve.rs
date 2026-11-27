//! Local user IDs Synapse knows but that carry no usable account: guests, the
//! server-notices user, and local room members without a `users` row. Each is
//! created deactivated, so nobody can register the name and inherit its
//! messages (or the notices user's power in every notices room).

use std::collections::BTreeSet;

use ruma::{OwnedUserId, ServerName, UserId};
use tuwunel_core::Result;
use tuwunel_service::Services;

use super::super::{
	Report,
	config::SynapseConfig,
	source::{Source, user_id},
};

/// Creates `user_id` deactivated unless an earlier run already did.
pub(super) async fn reserve(
	services: &Services,
	user_id: &UserId,
	report: &mut Report,
) -> Result {
	if !services.users.exists(user_id).await {
		services.users.create(user_id, None, None).await?;
	}

	Report::count(&mut report.reserved);
	Ok(())
}

/// Reserves every local member without a `users` row.
pub(super) async fn reserve_members(
	services: &Services,
	source: &Source,
	report: &mut Report,
) -> Result {
	let server_name = services.globals.server_name();
	for user_id in members_without_account(source, server_name, report).await? {
		reserve(services, &user_id, report).await?;
	}

	Ok(())
}

/// A room's senders are always its members, so `room_memberships` covers them
/// without scanning `events`.
pub(in super::super) async fn members_without_account(
	source: &Source,
	server_name: &ServerName,
	report: &mut Report,
) -> Result<BTreeSet<OwnedUserId>> {
	let pattern = format!("%:{server_name}");
	let rows = source
		.rows(
			"SELECT DISTINCT m.user_id FROM room_memberships m WHERE m.user_id LIKE $1 AND NOT \
			 EXISTS (SELECT 1 FROM users u WHERE u.name = m.user_id) ORDER BY 1",
			&[&pattern],
		)
		.await?;

	Ok(rows
		.iter()
		.filter_map(|row| report.keep("room_memberships", user_id(row, 0)))
		.filter(|user_id| user_id.server_name() == server_name)
		.collect())
}

/// Whether Synapse sends server notices as `user_id`, which tuwunel can't.
pub(in super::super) fn is_notices_user(config: &SynapseConfig, user_id: &UserId) -> bool {
	config
		.server_notices_localpart()
		.is_some_and(|localpart| user_id.localpart() == localpart)
}
