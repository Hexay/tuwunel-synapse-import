//! Users, their password hashes, admin rights and profiles.
//!
//! A delta or a resumed phase finds each user as an earlier run left them, so
//! every flag is set to Synapse's either way: deactivated, admin, locked,
//! suspended, the password hash, and profile fields Synapse cleared.

mod moderation;
mod modules;
mod profiles;
pub(super) mod reserve;
mod unmapped;

use std::collections::HashMap;

use ruma::{OwnedUserId, UserId};
use tuwunel_core::Result;
use tuwunel_service::{Services, users::PASSWORD_SENTINEL};

pub(super) use self::moderation::Restrictions;
use super::{
	Report,
	config::SynapseConfig,
	failpoint,
	mas::{self, Mas, users::MasUser},
	source::{Source, user_id},
};
use crate::source::Row;

/// A user's auth state, from Synapse or, with MAS, from MAS.
pub(super) struct Auth {
	password_hash: Option<String>,
	pub(super) admin: bool,
	pub(super) deactivated: bool,
	pub(super) guest: bool,
	pub(super) locked: bool,
}

pub(super) async fn import(
	services: &Services,
	config: &SynapseConfig,
	source: &Source,
	mas: Option<&Mas>,
	report: &mut Report,
) -> Result {
	let mas_users = mas_users(services, mas, report).await?;

	for row in user_rows(source).await? {
		let Some(user_id) = report.keep("users", user_id(&row, 0)) else {
			continue;
		};

		let auth = auth(&row, &user_id, mas_users.as_ref());
		if auth.guest || reserve::is_notices_user(config, &user_id) {
			reserve::reserve(services, &user_id, report).await?;
		} else {
			let restrictions = Restrictions::of(&row, auth.locked, config.requires_approval());
			import_user(services, &row, &user_id, auth, restrictions, report).await?;
		}

		failpoint::reached("accounts", report.users).await;
	}

	if config.server_notices_localpart().is_some() {
		report
			.skip("server notices: tuwunel sends none; the notices user is reserved".to_owned());
	}

	modules::report(services, config, report);
	unmapped::report(source, report).await?;
	reserve::reserve_members(services, source, report).await?;
	profiles::import(services, source, report).await
}

pub(super) async fn mas_users(
	services: &Services,
	mas: Option<&Mas>,
	report: &mut Report,
) -> Result<Option<HashMap<OwnedUserId, MasUser>>> {
	match mas {
		| Some(mas) => Ok(Some(mas::users::users(mas, services, report).await?)),
		| None => Ok(None),
	}
}

/// Every Synapse user: name, password hash, admin, deactivated, guest, locked,
/// suspended, shadow-banned, unapproved, erased.
pub(super) async fn user_rows(source: &Source) -> Result<Vec<Row>> {
	let suspended = source
		.column_or("users", "suspended", "FALSE")
		.await?;

	source
		.rows(
			&format!(
				"SELECT name, password_hash, admin <> 0, deactivated <> 0, is_guest <> 0, \
				 locked, {suspended}, shadow_banned IS TRUE, approved IS FALSE, EXISTS (SELECT \
				 1 FROM erased_users e WHERE e.user_id = users.name) FROM users ORDER BY name"
			),
			&[],
		)
		.await
}

/// With MAS, Synapse's copy went stale; users MAS doesn't know (appservice
/// users) never had a password.
pub(super) fn auth(
	row: &Row,
	user_id: &UserId,
	mas_users: Option<&HashMap<OwnedUserId, MasUser>>,
) -> Auth {
	let synapse = Auth {
		password_hash: row.get(1),
		admin: row.get(2),
		deactivated: row.get(3),
		guest: row.get(4),
		locked: row.get(5),
	};

	match mas_users.map(|users| users.get(user_id)) {
		| None => synapse,
		| Some(None) => Auth { password_hash: None, ..synapse },
		| Some(Some(user)) => Auth {
			password_hash: user.password_hash.clone(),
			admin: user.admin,
			deactivated: user.deactivated,
			guest: user.guest,
			locked: user.locked,
		},
	}
}

/// Whether Synapse erased the user's messages (GDPR erasure).
pub(super) fn erased(row: &Row) -> bool { row.get(9) }

/// Their events are already stored pruned (see `rooms::events::convert`); the
/// mark also serves them pruned over federation and shows in the admin API.
fn import_erased(services: &Services, row: &Row, user_id: &UserId, report: &mut Report) {
	if erased(row) {
		services.users.set_erased(user_id);
		Report::count(&mut report.erased);
	}
}

async fn import_user(
	services: &Services,
	row: &Row,
	user_id: &UserId,
	auth: Auth,
	restrictions: Restrictions,
	report: &mut Report,
) -> Result {
	let exists = services.users.exists(user_id).await;

	// A user without a password (SSO, appservice) is still active; an empty
	// value would mark the account deactivated.
	if !exists {
		let password = (!auth.deactivated).then_some(PASSWORD_SENTINEL);
		services
			.users
			.create(user_id, password, None)
			.await?;
	}

	// Before deactivating: tuwunel refuses to deactivate its last admin.
	import_admin(services, user_id, auth.admin && !auth.deactivated, exists, report).await?;

	if auth.deactivated {
		if exists && services.users.is_active(user_id).await {
			services.users.deactivate_account(user_id).await?;
		}

		import_erased(services, row, user_id, report);
		Report::count(&mut report.deactivated);
		return Ok(());
	}

	import_password(services, user_id, auth.password_hash.as_deref(), exists, report).await?;
	moderation::import(services, user_id, restrictions, report);
	import_erased(services, row, user_id, report);
	Report::count(&mut report.users);
	Ok(())
}

async fn import_admin(
	services: &Services,
	user_id: &UserId,
	admin: bool,
	exists: bool,
	report: &mut Report,
) -> Result {
	if admin {
		services.admin.make_user_admin(user_id).await?;
		Report::count(&mut report.admins);
	} else if exists && services.admin.revoke_admin(user_id).await? {
		report
			.pruned
			.push(format!("{user_id} admin rights"));
	}

	Ok(())
}

/// Synapse stores an empty hash for users an appservice registered. Without a
/// usable one, an existing account loses the hash an earlier run gave it, or
/// is reactivated.
async fn import_password(
	services: &Services,
	user_id: &UserId,
	hash: Option<&str>,
	exists: bool,
	report: &mut Report,
) -> Result {
	if let Some(hash) = hash.filter(|hash| !hash.is_empty()) {
		if services
			.users
			.set_password_hash(user_id, hash)
			.await
			.is_ok()
		{
			return Ok(());
		}

		report.skip(format!("{user_id}: unrecognized password hash; reset this password"));
	}

	let stored = services.users.password_hash(user_id).await;
	if exists && stored.is_ok_and(|stored| stored != PASSWORD_SENTINEL) {
		services
			.users
			.set_password(user_id, Some(PASSWORD_SENTINEL))
			.await?;
	}

	Ok(())
}
