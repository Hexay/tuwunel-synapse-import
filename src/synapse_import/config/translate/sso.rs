//! OIDC providers as `[[global.identity_provider]]` entries, with what of
//! Synapse's Jinja user mapping maps onto tuwunel's claims. The import matches
//! a user's Synapse SSO link to the entry with the same issuer.

use std::collections::HashMap;

use serde_yaml::Value;

use super::{Out, network::flow, string};
use crate::config::jinja::template_claim;

/// Claims tuwunel can take a new user's localpart from (`userid_claims`);
/// `login` only on a GitHub provider.
const LOCALPART_CLAIMS: &[&str] = &["preferred_username", "username", "nickname", "sub", "login"];

const JINJA_MAPPER: &str = "JinjaOidcMappingProvider";

pub(super) fn translate(out: &mut Out<'_>) {
	providers(out);
	templates(out);
}

fn providers(out: &mut Out<'_>) {
	let legacy = out
		.take("oidc_config")
		.filter(|p| p.get("enabled").and_then(Value::as_bool) == Some(true));

	let listed = out
		.take("oidc_providers")
		.and_then(Value::as_sequence)
		.into_iter()
		.flatten()
		.filter(|p| p.get("enabled").and_then(Value::as_bool) != Some(false));

	let mut issuers: HashMap<String, String> = HashMap::new();
	for provider in legacy.into_iter().chain(listed) {
		let field = |key: &str| provider.get(key).and_then(string);
		let Some(issuer) = field("issuer") else {
			continue;
		};

		let id = field("idp_id").unwrap_or_else(|| "oidc".to_owned());
		if let Some(first) = issuers.get(&issuer) {
			out.note(
				"global",
				format!(
					"REFUSED OIDC provider {id}: its issuer {issuer} is also {first}'s. tuwunel \
					 keys an identity by issuer and subject alone, so two entries with one \
					 issuer share their users' identities, and one whose subject claim a user \
					 can set lets them sign in as another's. Keep one provider per issuer"
				),
			);
			continue;
		}
		issuers.insert(issuer.clone(), id);

		let brand = field("idp_brand")
			.or_else(|| field("idp_id"))
			.unwrap_or_else(|| "oidc".to_owned());

		let mut lines = vec![
			"# The IdP's redirect URI changes from Synapse's /_synapse/client/oidc/callback to \
			 tuwunel's callback_url"
				.to_owned(),
			format!("brand = {}", toml::Value::from(brand.as_str())),
			format!("issuer_url = {}", toml::Value::from(issuer)),
		];

		for (synapse, ours) in [
			("client_id", "client_id"),
			("client_secret", "client_secret"),
			("client_secret_path", "client_secret_file"),
		] {
			if let Some(value) = field(synapse) {
				lines.push(format!("{ours} = {}", toml::Value::from(value)));
			}
		}

		let discover = provider
			.get("discover")
			.and_then(Value::as_bool)
			.unwrap_or(true);
		lines.push(format!("discovery = {discover}"));
		requirement_lines(provider, &mut lines);
		if let Some(mapping) = provider.get("user_mapping_provider") {
			mapping_lines(mapping, &brand, &mut lines);
		}

		out.table("global.identity_provider", lines);
	}
}

/// Synapse lets in only IdP accounts whose claims meet attribute_requirements;
/// tuwunel has no claim gate, so a gated provider registers no new users.
/// Accounts the import linked can still log in: gate them at the IdP.
fn requirement_lines(provider: &Value, lines: &mut Vec<String>) {
	let Some(requirements) = provider
		.get("attribute_requirements")
		.filter(|r| r.as_sequence().is_none_or(|r| !r.is_empty()))
	else {
		return;
	};

	lines.push(format!(
		"# REFUSED attribute_requirements {}: tuwunel checks no claims, so new users can't \
		 register through this provider; users the import linked log in unchecked. Restrict the \
		 client to those accounts at the IdP, then drop registration = false if wanted",
		flow(requirements)
	));
	lines.push("registration = false".to_owned());
}

/// Synapse's default (Jinja) mapping: a template that only reads one claim
/// maps; anything else is noted as not translated, and a custom module is
/// refused outright.
fn mapping_lines(mapping: &Value, brand: &str, lines: &mut Vec<String>) {
	if let Some(module) = mapping
		.get("module")
		.and_then(Value::as_str)
		.filter(|module| !module.ends_with(JINJA_MAPPER))
	{
		lines.push(format!(
			"# REFUSED user_mapping_provider module {module}: tuwunel runs no Synapse code; the \
			 import skips the SSO links it made. Choose subject_claim and userid_claims by hand"
		));
		return;
	}

	let Some(config) = mapping.get("config") else {
		return;
	};

	let template = |key: &str| config.get(key).and_then(Value::as_str);
	let subject = template("subject_template")
		.map(|t| template_claim(t, false).ok_or(t))
		.or_else(|| {
			config
				.get("subject_claim")
				.and_then(Value::as_str)
				.map(Ok)
		});

	match subject {
		| Some(Ok(claim)) if claim != "sub" =>
			lines.push(format!("subject_claim = {}", toml::Value::from(claim))),
		| Some(Err(template)) => lines.push(format!(
			"# REFUSED subject_template {template:?}: it is more than one claim, so tuwunel \
			 can't key links by it; the import skips the SSO links it made"
		)),
		| _ => {},
	}

	if let Some(localpart) = template("localpart_template") {
		match template_claim(localpart, true).filter(|claim| localpart_claim(claim, brand)) {
			| Some(claim) =>
				lines.push(format!("userid_claims = [{}]", toml::Value::from(claim))),
			| None => lines.push(format!(
				"# localpart_template {localpart:?} not translated: tuwunel takes a new user's \
				 localpart from preferred_username, username, nickname, sub, login (GitHub) or \
				 email"
			)),
		}
	}

	for key in ["display_name_template", "email_template", "picture_claim"] {
		if let Some(value) = template(key) {
			lines.push(format!(
				"# {key} {value:?} not translated: tuwunel reads the standard name, email and \
				 picture claims"
			));
		}
	}

	for key in ["extra_attributes", "confirm_localpart"] {
		if let Some(value) = config.get(key) {
			lines.push(format!("# {key} {} has no equivalent", flow(value)));
		}
	}
}

fn localpart_claim(claim: &str, brand: &str) -> bool {
	LOCALPART_CLAIMS.contains(&claim) && (claim != "login" || brand == "github")
}

/// Synapse's Jinja page templates and SSO settings tuwunel has no use for.
fn templates(out: &mut Out<'_>) {
	if let Some(dir) = out
		.take("templates")
		.and_then(|t| t.get("custom_template_directory"))
		.and_then(string)
	{
		out.note(
			"global",
			format!(
				"templates.custom_template_directory {dir}: tuwunel renders its own SSO and \
				 email pages; Synapse's Jinja templates are not used"
			),
		);
	}

	let Some(sso) = out.take("sso") else {
		return;
	};

	for key in ["client_whitelist", "update_profile_information", "template_dir"] {
		if let Some(value) = sso.get(key) {
			out.note("global", format!("sso.{key} {} has no equivalent", flow(value)));
		}
	}
}
