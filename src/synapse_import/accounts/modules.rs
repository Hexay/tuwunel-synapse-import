//! An LDAP password provider is the one Synapse module with a tuwunel
//! counterpart: its users have no Synapse password, and log in again only
//! through tuwunel's own `[global.ldap]`, which finds their existing accounts
//! by localpart. Preflight's config audit warns about every module; this adds
//! the report line while `[global.ldap]` is off.

use tuwunel_service::Services;

use super::super::{Report, config::SynapseConfig};

pub(super) fn report(services: &Services, config: &SynapseConfig, report: &mut Report) {
	if services.config.ldap.enable {
		return;
	}

	for module in config
		.modules
		.iter()
		.chain(&config.password_providers)
	{
		let name = &module.module;
		if is_ldap(name) {
			report.skip(format!(
				"Synapse module {name}: LDAP users have no password here and can't log in until \
				 tuwunel's [global.ldap] is enabled"
			));
		}
	}
}

fn is_ldap(module: &str) -> bool { module.starts_with("ldap_auth_provider.") }

#[cfg(test)]
mod tests {
	use super::is_ldap;

	#[test]
	fn the_ldap3_provider_is_recognized_in_both_forms() {
		assert!(is_ldap("ldap_auth_provider.LdapAuthProviderModule"));
		assert!(is_ldap("ldap_auth_provider.LdapAuthProvider"));
		assert!(!is_ldap("synapse_spamcheck_badlist.BadListFilter"));
	}
}
