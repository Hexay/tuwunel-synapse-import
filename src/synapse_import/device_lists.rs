//! Device-list changes per room, and the hand-over of every peer. The crypto
//! phase stores keys before the rooms phase writes memberships, so no room
//! records them; a client whose sync position tuwunel can't read restarts from
//! zero and must still be told to re-query every peer, whose devices may have
//! changed since it last synced.
//!
//! Runs after receipts and presence: each peer's EDU window starts after them,
//! since Synapse already sent them, and before the changes marked here, which
//! make every peer resync our users' devices. Each peer is also woken at the
//! first start, so one that backed off from us while we were down hears from
//! us and sends what it held back.

use futures::StreamExt;
use ruma::OwnedServerName;
use tuwunel_core::Result;
use tuwunel_service::Services;

pub(super) async fn import(services: &Services) -> Result {
	let through = services.globals.current_count();
	let servers: Vec<OwnedServerName> = services
		.state_cache
		.servers()
		.filter(|server| std::future::ready(!services.globals.server_is_ours(server)))
		.map(ToOwned::to_owned)
		.collect()
		.await;

	for server in &servers {
		services
			.sending
			.skip_edus_through(server, through);
		services.sending.wake_at_next_start(server);
	}

	let rooms: Vec<_> = services
		.metadata
		.iter_ids()
		.map(ToOwned::to_owned)
		.collect()
		.await;

	for room_id in rooms {
		services
			.users
			.mark_room_members_device_lists_changed(&room_id)
			.await;
	}

	Ok(())
}
