//! Links users to their single sign-on identities, so they keep their accounts
//! when they next log in through the same identity provider.
//!
//! tuwunel keys an identity by the provider's issuer and its subject claim
//! (`sub` unless the provider sets `subject_claim`), so a Synapse or MAS
//! provider is matched to a tuwunel `identity_provider` by issuer, and linked
//! only when both take the external ID from the same claim.

use ruma::UserId;
use tuwunel_core::{Result, config::IdentityProvider};
use tuwunel_service::{Services, oauth::sessions::Adoption};
use url::Url;

use super::{
	Report,
	config::{OidcProvider, SynapseConfig, jinja::template_claim},
	mas::Mas,
	source::{Source, user_id},
};

const SUB: &str = "sub";

pub(super) async fn import(
	services: &Services,
	config: &SynapseConfig,
	source: &Source,
	mas: Option<&Mas>,
	report: &mut Report,
) -> Result {
	if let Some(mas) = mas {
		return import_mas(services, mas, report).await;
	}

	let rows = source
		.rows(
			"SELECT auth_provider, external_id, user_id FROM user_external_ids ORDER BY user_id",
			&[],
		)
		.await?;

	for row in rows {
		let (auth_provider, external_id): (&str, &str) = (row.get(0), row.get(1));
		let Some(user_id) = report.keep("user_external_ids", user_id(&row, 2)) else {
			continue;
		};

		if !services.users.is_active(&user_id).await {
			continue;
		}

		let Some(synapse_provider) = config.oidc_provider(auth_provider) else {
			report.skip(format!(
				"{user_id}: identity provider {auth_provider:?} isn't an OIDC provider in \
				 Synapse's config, and tuwunel supports only OIDC"
			));
			continue;
		};

		let issuer = &synapse_provider.issuer;
		let claim = subject_claim(synapse_provider);
		link(services, &user_id, issuer, external_id, claim, report).await?;
	}

	Ok(())
}

async fn import_mas(services: &Services, mas: &Mas, report: &mut Report) -> Result {
	for row in mas.links(services).await? {
		let (issuer, subject, by_sub): (&str, &str, bool) = (row.get(0), row.get(1), row.get(3));
		let Some(user_id) = report.keep("upstream_oauth_links", user_id(&row, 2)) else {
			continue;
		};

		if services.users.is_active(&user_id).await {
			let claim = by_sub.then_some(SUB);
			link(services, &user_id, issuer, subject, claim, report).await?;
		}
	}

	Ok(())
}

/// `claim` is the one Synapse took `subject` from; `None` for a template of
/// more than one claim or a mapping module, which no tuwunel provider
/// reproduces.
async fn link(
	services: &Services,
	user_id: &UserId,
	issuer: &str,
	subject: &str,
	claim: Option<&str>,
	report: &mut Report,
) -> Result {
	let Some(claim) = claim else {
		report.skip(format!(
			"{user_id}: their {issuer} identity is keyed by a template or mapping module, which \
			 tuwunel can't match"
		));
		return Ok(());
	};

	let Some(provider) = matching_provider(services, issuer) else {
		report.skip(format!(
			"{user_id}: no identity_provider in tuwunel's config has issuer_url {issuer:?} (a \
			 trailing slash aside); add it and import again to keep these logins"
		));
		return Ok(());
	};

	let tuwunel_claim = provider.subject_claim.as_deref().unwrap_or(SUB);
	if claim != tuwunel_claim {
		report.skip(format!(
			"{user_id}: their {issuer} identity is keyed by the {claim:?} claim; set \
			 subject_claim = {claim:?} on that identity_provider and import again to keep it"
		));
		return Ok(());
	}

	let adoption = services
		.oauth
		.sessions
		.adopt_subject(provider, subject, user_id)
		.await?;

	match adoption {
		| Adoption::Adopted | Adoption::AlreadyBound => Report::count(&mut report.sso),
		| Adoption::Absent =>
			report.skip(format!("{user_id}: no local account to link their {issuer} identity to")),
		| Adoption::Collision => report.skip(format!(
			"{user_id}: their {issuer} identity is already linked to another user"
		)),
		| Adoption::Invalid => report.skip(format!(
			"{user_id}: their {issuer} identity's subject {subject:?} is unusable"
		)),
	}

	Ok(())
}

/// tuwunel keys GitHub identities by `https://github.com/` whatever its
/// `issuer_url`, as Synapse's GitHub preset names it.
fn matching_provider<'a>(services: &'a Services, issuer: &str) -> Option<&'a IdentityProvider> {
	let issuer = Url::parse(issuer).ok()?;

	services
		.config
		.identity_provider
		.values()
		.find(|provider| {
			provider
				.issuer_url
				.as_ref()
				.is_some_and(|url| same_issuer(url, &issuer))
				|| (provider.brand == "github" && issuer.host_str() == Some("github.com"))
		})
}

/// Issuers compared as URLs, ignoring a trailing slash, which providers and
/// their configs often disagree on.
fn same_issuer(a: &Url, b: &Url) -> bool {
	a.as_str().trim_end_matches('/') == b.as_str().trim_end_matches('/')
}

/// The claim Synapse's mapping provider took the external ID from: `sub` by
/// default, else `subject_claim`, or the one claim a `subject_template`
/// reads; `None` for any other template or a custom module.
pub(super) fn subject_claim(provider: &OidcProvider) -> Option<&str> {
	let Some(mapping) = &provider.user_mapping_provider else {
		return Some(SUB);
	};

	let custom_module = mapping
		.get("module")
		.and_then(serde_yaml::Value::as_str)
		.is_some_and(|module| !module.ends_with("JinjaOidcMappingProvider"));

	if custom_module {
		return None;
	}

	let config = mapping.get("config");
	if let Some(template) = config.and_then(|config| config.get("subject_template")) {
		return template
			.as_str()
			.and_then(|template| template_claim(template, false));
	}

	config
		.and_then(|config| config.get("subject_claim"))
		.map_or(Some(SUB), serde_yaml::Value::as_str)
}

#[cfg(test)]
mod tests {
	use url::Url;

	use super::{OidcProvider, same_issuer, subject_claim};

	fn claim(mapping: &str) -> Option<String> {
		let yaml = format!("issuer: https://idp.example/\n{mapping}");
		let provider: OidcProvider = serde_yaml::from_str(&yaml).expect("a valid provider");

		subject_claim(&provider).map(ToOwned::to_owned)
	}

	#[test]
	fn default_mapping_uses_sub() {
		assert_eq!(claim("").as_deref(), Some("sub"));
		assert_eq!(
			claim("user_mapping_provider:\n  config:\n    localpart_template: x\n").as_deref(),
			Some("sub")
		);
		assert_eq!(
			claim("user_mapping_provider:\n  config:\n    subject_claim: sub\n").as_deref(),
			Some("sub")
		);
	}

	#[test]
	fn other_claims_are_named_and_templates_and_modules_unmatchable() {
		assert_eq!(
			claim("user_mapping_provider:\n  config:\n    subject_claim: id\n").as_deref(),
			Some("id")
		);
		assert_eq!(
			claim(
				"user_mapping_provider:\n  config:\n    subject_template: '{{ user.email }}'\n"
			)
			.as_deref(),
			Some("email")
		);
		assert_eq!(
			claim(
				"user_mapping_provider:\n  config:\n    subject_template: 'gh-{{ user.id }}'\n    \
				 subject_claim: id\n"
			),
			None
		);
		assert_eq!(claim("user_mapping_provider:\n  module: my_module.Mapper\n"), None);
		assert_eq!(
			claim(
				"user_mapping_provider:\n  module: \
				 synapse.handlers.oidc.JinjaOidcMappingProvider\n"
			)
			.as_deref(),
			Some("sub")
		);
	}

	#[test]
	fn issuers_match_regardless_of_a_trailing_slash() {
		let url = |s: &str| Url::parse(s).expect("a valid URL");
		assert!(same_issuer(&url("https://idp.example"), &url("https://idp.example/")));
		assert!(same_issuer(
			&url("https://idp.example/realms/a/"),
			&url("https://idp.example/realms/a")
		));
		assert!(!same_issuer(
			&url("https://idp.example/realms/a"),
			&url("https://idp.example/realms/b")
		));
	}
}
