//! Which user an RPC service from dom0 runs as.

/// Services that always run as root, whatever user dom0 names. qubes.PostInstall: dom0's
/// qvm-template-postprocess calls it as the default user right after installing a
/// template, and its feature requests go through qubesdb-agent's root-only outbox; as
/// "user" every request failed silently and the template never got vmexec, gui and the
/// rest. Only dom0 may call it, and dom0 can already run anything as root.
pub const ROOT_SERVICES: &[&str] = &["qubes.PostInstall"];

/// The user to run `service` (the name, without +argument) as, for a call naming `requested`.
pub fn service_user<'a>(service: &str, requested: &'a str) -> &'a str {
    if ROOT_SERVICES.contains(&service) {
        "root"
    } else {
        requested
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_install_always_runs_as_root() {
        assert_eq!(service_user("qubes.PostInstall", "user"), "root");
        assert_eq!(service_user("qubes.PostInstall", "root"), "root");
    }

    #[test]
    fn other_services_run_as_requested() {
        assert_eq!(service_user("qubes.VMShell", "user"), "user");
        assert_eq!(service_user("qubes.VMExec", "root"), "root");
        assert_eq!(service_user("qubes.PostInstallX", "user"), "user");
        assert_eq!(service_user("qubes.postinstall", "user"), "user");
    }
}
