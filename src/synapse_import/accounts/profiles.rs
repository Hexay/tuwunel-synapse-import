//! Profiles: display names, avatars and custom fields (MSC4133).

use std::collections::HashSet;

use futures::StreamExt;
use ruma::{OwnedMxcUri, UserId, profile::ProfileFieldName};
use serde_json::Value;
use tuwunel_core::{Result, err};
use tuwunel_service::{Services, profile::Propagation};

use super::super::{
	Report,
	source::{Row, Source, json},
};

pub(super) async fn import(services: &Services, source: &Source, report: &mut Report) -> Result {
	let server_name = services.globals.server_name();

	// `user_id` here is the localpart.
	let fields = source
		.column_or("profiles", "fields", "NULL")
		.await?;
	let rows = source
		.rows(
			&format!(
				"SELECT user_id, displayname, avatar_url, CAST({fields} AS TEXT) FROM profiles"
			),
			&[],
		)
		.await?;

	for row in rows {
		let localpart: &str = row.get(0);
		let user_id = UserId::parse_with_server_name(localpart, server_name)
			.map_err(|e| err!("profile of {localpart:?}: {e}"));
		let Some(user_id) = report.keep("profiles", user_id) else {
			continue;
		};

		if !services.users.is_active(&user_id).await {
			continue;
		}

		import_one(services, &user_id, &row, report).await?;
		Report::count(&mut report.profiles);
	}

	Ok(())
}

async fn import_one(
	services: &Services,
	user_id: &UserId,
	row: &Row,
	report: &mut Report,
) -> Result {
	let mut kept: HashSet<String> = HashSet::new();

	let displayname: Option<String> = row.get(1);
	if displayname.is_some() {
		services
			.profile
			.set_displayname(user_id, displayname.as_deref(), None)
			.await?;

		kept.insert(ProfileFieldName::DisplayName.as_str().to_owned());
	}

	let avatar_url: Option<String> = row.get(2);
	if let Some(avatar_url) = avatar_url {
		let avatar_url = OwnedMxcUri::from(avatar_url);
		services
			.profile
			.set_avatar_url(user_id, Some(&avatar_url), None)
			.await?;

		kept.insert(ProfileFieldName::AvatarUrl.as_str().to_owned());
	}

	let fields = row
		.get::<_, Option<&str>>(3)
		.and_then(|fields| report.keep(format_args!("{user_id} profile fields"), json(fields)));
	if let Some(fields) = fields {
		kept.extend(import_fields(services, user_id, &fields, report).await);
	}

	clear_others(services, user_id, &kept).await
}

/// Each field is set on its own, so tuwunel's checks reject only the field
/// that fails them. Returns the names of those set.
async fn import_fields(
	services: &Services,
	user_id: &UserId,
	fields: &Value,
	report: &mut Report,
) -> Vec<String> {
	let mut set = Vec::new();
	for (name, value) in fields.as_object().into_iter().flatten() {
		let field = [(ProfileFieldName::from(name.as_str()), Some(value.clone()))];
		match services
			.profile
			.set_profile_keys(user_id, &field, Some(Propagation::None))
			.await
		{
			| Ok(()) => set.push(name.clone()),
			| Err(e) => report.skip(format!("{user_id}: profile field {name:?}: {e}")),
		}
	}

	set
}

/// What an earlier run (a shadow, a resumed phase) stored that Synapse has
/// since cleared. Room member events keep Synapse's own values.
async fn clear_others(services: &Services, user_id: &UserId, kept: &HashSet<String>) -> Result {
	let stale: Vec<(ProfileFieldName, Option<Value>)> = services
		.profile
		.profile_field_names(user_id)
		.filter(|name| futures::future::ready(!kept.contains(name.as_str())))
		.map(|name| (name, None))
		.collect()
		.await;

	if stale.is_empty() {
		return Ok(());
	}

	services
		.profile
		.set_profile_keys(user_id, &stale, Some(Propagation::None))
		.await
}
