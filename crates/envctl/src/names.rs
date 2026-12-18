//! Every name, label and image the engine layer uses. See "Names and
//! labels" in `docs/engine.md`. Nothing else spells these out.

/// The workspace image.
pub const WORKSPACE_IMAGE: &str = "localhost/envctl-workspace:dev";
/// The egress proxy's image.
pub const PROXY_IMAGE: &str = "localhost/envctl-egress-proxy:dev";
/// The proxy's name on the internal network.
pub const PROXY_ALIAS: &str = "envctl-proxy";
/// Where the runner listens, inside the workspace.
pub const RUNNER_SOCKET: &str = "/run/envctl/runner.sock";
/// The label key that names the environment.
pub const LABEL_ENV: &str = "envctl.env";
/// The label that marks a resource as envctl's.
pub const LABEL_MANAGED: &str = "envctl.managed=1";

pub fn internal_network(env: &str) -> String {
    format!("envctl-{env}-int")
}

pub fn egress_network(env: &str) -> String {
    format!("envctl-{env}-out")
}

pub fn proxy(env: &str) -> String {
    format!("envctl-{env}-proxy")
}

pub fn workspace(env: &str) -> String {
    format!("envctl-{env}-ws")
}

pub fn volume(env: &str, n: u32) -> String {
    format!("envctl-{env}-vol-{n}")
}

pub fn claude_volume(env: &str) -> String {
    format!("envctl-{env}-claude")
}

pub fn hostkey_secret(env: &str) -> String {
    format!("envctl-{env}-hostkey")
}

pub fn authkey_secret(env: &str) -> String {
    format!("envctl-{env}-authkey")
}

/// The two labels, as `key=value` arguments.
pub fn labels(env: &str) -> [String; 2] {
    [format!("{LABEL_ENV}={env}"), LABEL_MANAGED.to_owned()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_in_the_spec_table() {
        assert_eq!(internal_network("p"), "envctl-p-int");
        assert_eq!(egress_network("p"), "envctl-p-out");
        assert_eq!(proxy("p"), "envctl-p-proxy");
        assert_eq!(workspace("p"), "envctl-p-ws");
        assert_eq!(volume("p", 3), "envctl-p-vol-3");
        assert_eq!(claude_volume("p"), "envctl-p-claude");
        assert_eq!(hostkey_secret("p"), "envctl-p-hostkey");
        assert_eq!(authkey_secret("p"), "envctl-p-authkey");
    }

    #[test]
    fn the_labels_and_images() {
        assert_eq!(labels("p"), ["envctl.env=p", "envctl.managed=1"]);
        assert_eq!(LABEL_ENV, "envctl.env");
        assert_eq!(LABEL_MANAGED, "envctl.managed=1");
        assert_eq!(PROXY_IMAGE, "localhost/envctl-egress-proxy:dev");
        assert_eq!(WORKSPACE_IMAGE, "localhost/envctl-workspace:dev");
        assert_eq!(PROXY_ALIAS, "envctl-proxy");
    }
}
