//! Locks, suspensions, and the Synapse restrictions tuwunel has no exact
//! equivalent for, mapped to the closest one so no restricted user comes out
//! unrestricted.

use ruma::UserId;
use tuwunel_service::Services;

use super::super::{Report, source::Row};

/// What tuwunel should enforce for a Synapse user row.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(in super::super) struct Restrictions {
	pub(in super::super) locked: bool,
	pub(in super::super) suspended: bool,
	pub(in super::super) shadow_banned: bool,
	/// Pending approval where Synapse enforces it (`requires_approval`); a
	/// false `approved` is otherwise a flag Synapse never checks.
	pub(in super::super) unapproved: bool,
}

impl Restrictions {
	/// `locked` is Synapse's or, with MAS, MAS's.
	pub(in super::super) fn of(row: &Row, locked: bool, requires_approval: bool) -> Self {
		Self {
			locked,
			suspended: row.get(6),
			shadow_banned: row.get(7),
			unapproved: requires_approval && row.get::<_, bool>(8),
		}
	}

	/// A shadow ban becomes a suspension; a pending approval, a lock.
	pub(in super::super) fn enforced(self) -> (bool, bool) {
		(self.locked || self.unapproved, self.suspended || self.shadow_banned)
	}
}

/// Synapse doesn't record who locked or suspended a user, so the server user
/// stands in. A restriction Synapse lifted since an earlier run is cleared.
pub(super) fn import(
	services: &Services,
	user_id: &UserId,
	restrictions: Restrictions,
	report: &mut Report,
) {
	let by = &services.globals.server_user;
	let (locked, suspended) = restrictions.enforced();
	if locked {
		services.users.set_locked(user_id, by);
		Report::count(&mut report.locked);
	} else {
		services.users.clear_locked(user_id);
	}

	if suspended {
		services.users.set_suspended(user_id, by);
		Report::count(&mut report.suspended);
	} else {
		services.users.clear_suspended(user_id);
	}

	if restrictions.shadow_banned && !restrictions.suspended {
		report.skip(format!(
			"{user_id}: tuwunel has no shadow ban; suspended instead, so they can still read \
			 but their sends now fail visibly"
		));
	}

	if restrictions.unapproved && !restrictions.locked {
		report.skip(format!(
			"{user_id}: tuwunel has no registration approval; locked instead until an admin \
			 unlocks them"
		));
	}
}

#[cfg(test)]
mod tests {
	use super::Restrictions;

	#[test]
	fn shadow_ban_suspends_and_pending_approval_locks() {
		let none = Restrictions::default();
		assert_eq!(none.enforced(), (false, false));
		assert_eq!(Restrictions { shadow_banned: true, ..none }.enforced(), (false, true));
		assert_eq!(Restrictions { unapproved: true, ..none }.enforced(), (true, false));
		assert_eq!(
			Restrictions { locked: true, suspended: true, ..none }.enforced(),
			(true, true)
		);
	}
}
