//! The one shape of Synapse's Jinja mapping templates that maps onto a
//! tuwunel claim: `{{ user.<claim> }}`.

/// The claim a template reads, if that is all it does; `lower_ok` also
/// allows `| lower` (tuwunel lowercases localparts anyway).
pub(crate) fn template_claim(template: &str, lower_ok: bool) -> Option<&str> {
	let inner = template
		.trim()
		.strip_prefix("{{")?
		.strip_suffix("}}")?;

	let mut parts = inner.split('|').map(str::trim);
	let claim = parts.next()?.strip_prefix("user.")?;
	let filters_ok = parts.all(|filter| lower_ok && filter == "lower");
	let plain = !claim.is_empty()
		&& claim
			.chars()
			.all(|c| c.is_ascii_alphanumeric() || c == '_');

	(filters_ok && plain).then_some(claim)
}

#[cfg(test)]
mod tests {
	use super::template_claim;

	#[test]
	fn only_a_single_claim_maps() {
		assert_eq!(
			template_claim("{{ user.preferred_username }}", false),
			Some("preferred_username")
		);
		assert_eq!(template_claim(" {{user.id}} ", false), Some("id"));
		assert_eq!(template_claim("{{ user.login | lower }}", true), Some("login"));
		assert_eq!(template_claim("{{ user.login | lower }}", false), None);
		assert_eq!(template_claim("{{ user.email.split('@')[0] }}", true), None);
		assert_eq!(template_claim("gh-{{ user.id }}", false), None);
		assert_eq!(template_claim("{{ user.given_name }} {{ user.family_name }}", false), None);
		assert_eq!(template_claim("{{ user.name | truncate(5) }}", true), None);
	}
}
