//! Writes for `--import-synapse`, which carries over the unread counts, read
//! stamps and notification list the live append and receipt paths would have
//! built up. Each overwrites, so a resumed import can repeat it. Also the
//! reads a delta and the verification need beyond `get_notifications`.

use futures::{Stream, StreamExt};
use ruma::{EventId, OwnedUserId, RoomId, UserId};
use tuwunel_core::{
	Result, implement,
	utils::stream::{ReadyExt, TryIgnore},
};
use tuwunel_database::{Deserialized, Ignore, Interfix, Json};

use super::Notified;
use crate::rooms::short::ShortRoomId;

/// Sets one unread counter pair: the main timeline's, or a thread's.
#[implement(super::Service)]
pub fn import_unread_counts(
	&self,
	user_id: &UserId,
	room_id: &RoomId,
	thread_root: Option<&EventId>,
	(notifications, highlights): (u64, u64),
) {
	let db = &self.db;
	match thread_root {
		| None => {
			db.userroomid_notificationcount
				.put((user_id, room_id), notifications);
			db.userroomid_highlightcount
				.put((user_id, room_id), highlights);
		},
		| Some(root) => {
			db.userroomid_notificationcount
				.put((user_id, room_id, root), notifications);
			db.userroomid_highlightcount
				.put((user_id, room_id, root), highlights);
		},
	}
}

/// Stamps the room, or one thread, read up to the PDU at `count`.
#[implement(super::Service)]
pub fn import_last_read(
	&self,
	user_id: &UserId,
	room_id: &RoomId,
	thread_root: Option<&EventId>,
	count: u64,
) {
	let db = &self.db.roomuserid_lastnotificationread;
	match thread_root {
		| None => db.put((room_id, user_id), count),
		| Some(root) => db.put((room_id, user_id, root), count),
	}
}

/// Adds the user's notification for the PDU at `count`, indexed by its room.
#[implement(super::Service)]
pub fn import_notification(&self, user_id: &UserId, count: u64, notified: &Notified) {
	self.db
		.useridcount_notification
		.put((user_id, count), Json(notified));
	self.db
		.roomuseridcount_synapsenotified
		.put_raw((notified.sroomid, user_id, count), []);
}

/// Indexes every listed notification by its room, as `import_notification`
/// does: for a database whose list was imported without the index. Returns
/// how many it indexed.
#[implement(super::Service)]
pub async fn index_notifications(&self) -> usize {
	let index = &self.db.roomuseridcount_synapsenotified;
	self.db
		.useridcount_notification
		.stream()
		.ignore_err()
		.ready_fold(
			0_usize,
			|indexed, ((user_id, count), notified): ((&UserId, u64), Notified)| {
				index.put_raw((notified.sroomid, user_id, count), []);
				indexed.saturating_add(1)
			},
		)
		.await
}

/// Who the importer listed a notification for in the room, and at which
/// counts, without reading the list. Only the importer keeps this index: what
/// tuwunel itself notifies once it serves isn't in it.
#[implement(super::Service)]
pub fn room_notification_counts(
	&self,
	sroomid: ShortRoomId,
) -> impl Stream<Item = (OwnedUserId, u64)> + Send + '_ {
	self.db
		.roomuseridcount_synapsenotified
		.keys_prefix(&(sroomid, Interfix))
		.ignore_err()
		.map(|(_, user_id, count): (Ignore, &UserId, u64)| (user_id.to_owned(), count))
}

/// The counts the user's notifications are listed at, without reading them.
#[implement(super::Service)]
pub fn notification_counts<'a>(
	&'a self,
	user_id: &'a UserId,
) -> impl Stream<Item = u64> + Send + 'a {
	self.db
		.useridcount_notification
		.keys_prefix(&(user_id, Interfix))
		.ignore_err()
		.map(|(_, count): (Ignore, u64)| count)
}

/// The user's notification at `count`.
#[implement(super::Service)]
pub async fn get_notification(&self, user_id: &UserId, count: u64) -> Result<Notified> {
	self.db
		.useridcount_notification
		.qry(&(user_id, count))
		.await
		.deserialized()
}

/// Removes the user's notification at `count` in the room `sroomid`.
#[implement(super::Service)]
pub fn remove_notification(&self, user_id: &UserId, count: u64, sroomid: ShortRoomId) {
	self.db
		.useridcount_notification
		.del((user_id, count));
	self.db
		.roomuseridcount_synapsenotified
		.del((sroomid, user_id, count));
}

#[cfg(test)]
mod tests {
	use futures::StreamExt;
	use ruma::{push::Action, user_id};
	use tuwunel_core::{Result, config::Figment};
	use tuwunel_database::Json;

	use crate::{pusher::Notified, test_utils::fixture};

	fn notified(sroomid: u64) -> Notified {
		Notified {
			ts: 1,
			sroomid,
			tag: None,
			actions: vec![Action::Notify].into(),
		}
	}

	#[tokio::test]
	async fn the_room_index_follows_the_imported_list() -> Result {
		let Some(fixture) = fixture(Figment::new()).await? else {
			return Ok(());
		};

		let pusher = &fixture.services.pusher;
		let (alice, bob) = (user_id!("@alice:example.com"), user_id!("@bob:example.com"));
		pusher.import_notification(alice, 10, &notified(1));
		pusher.import_notification(bob, 11, &notified(1));
		pusher.import_notification(alice, 12, &notified(2));
		pusher.remove_notification(bob, 11, 1);

		let room = async |sroomid| {
			pusher
				.room_notification_counts(sroomid)
				.collect::<Vec<_>>()
				.await
		};
		assert_eq!(room(1).await, [(alice.to_owned(), 10)]);
		assert_eq!(room(2).await, [(alice.to_owned(), 12)]);

		// Listed without the index, as a binary from before it imported the list.
		pusher
			.db
			.useridcount_notification
			.put((bob, 13_u64), Json(notified(1)));
		assert_eq!(room(1).await, [(alice.to_owned(), 10)]);
		assert_eq!(pusher.index_notifications().await, 3);
		assert_eq!(room(1).await, [(alice.to_owned(), 10), (bob.to_owned(), 13)]);

		Ok(())
	}
}
