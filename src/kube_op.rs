//! Cluster reads described once. [`KubeOp::kubectl_args`] is the command the command strip
//! and history show, the text Copy puts on the clipboard, and what runs when the read goes
//! through kubectl. A native API path for the same op must answer what that command would.
use crate::backend::{kube_args, kube_read_args, pod_log_args, resource_args, ListSelector};
use crate::backend::{ALL_NAMESPACES, REQUEST_TIMEOUT};

/// Which kubeconfig, context and namespace a call targets. Empty strings mean kubectl's own
/// defaults; `namespace` may be [`ALL_NAMESPACES`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub config: String,
    pub context: String,
    pub namespace: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KubeOp {
    /// `get <resource> -o json`, across namespaces when the target asks for all of them.
    List {
        target: Target,
        resource: &'static str,
        selector: Option<ListSelector>,
    },
    /// `get <resource>/<name> -o yaml` for the YAML tab.
    Get {
        target: Target,
        resource: &'static str,
        name: String,
    },
    /// `top nodes` or `top pods` for the usage charts.
    Top { target: Target, nodes: bool },
    /// `logs <pod>`; `container` may be [`crate::backend::ALL_CONTAINERS`].
    Logs {
        target: Target,
        pod: String,
        container: String,
        previous: bool,
        follow: bool,
    },
}

impl KubeOp {
    /// The kubectl arguments for this op, exactly as the app has always run them.
    pub fn kubectl_args(&self) -> Vec<String> {
        match self {
            Self::List {
                target: t,
                resource,
                selector,
            } => {
                let mut args = resource_args(&t.context, &t.config, &t.namespace, resource);
                match selector {
                    Some(ListSelector::Labels(s)) => args.push(format!("--selector={s}")),
                    Some(ListSelector::Fields(s)) => args.push(format!("--field-selector={s}")),
                    None => {}
                }
                args
            }
            Self::Get {
                target: t,
                resource,
                name,
            } => {
                let mut a = kube_args(&t.context, &t.config, &t.namespace);
                a.extend([
                    "get".into(),
                    format!("{resource}/{name}"),
                    "-o".into(),
                    "yaml".into(),
                    REQUEST_TIMEOUT.into(),
                ]);
                a
            }
            Self::Top { target: t, nodes } => {
                let mut a = kube_read_args(&t.context, &t.config, &t.namespace);
                let what = if *nodes { "nodes" } else { "pods" };
                a.extend(["top".into(), what.into(), "--no-headers".into()]);
                if !nodes && t.namespace == ALL_NAMESPACES {
                    a.push("-A".into());
                }
                a
            }
            Self::Logs {
                target: t,
                pod,
                container,
                previous,
                follow,
            } => {
                let mut a = kube_args(&t.context, &t.config, &t.namespace);
                a.extend(pod_log_args(pod, container, *previous, *follow));
                a
            }
        }
    }
}

/// The field manager kubectl uses for `apply --server-side` when `--field-manager` is not
/// given. Native applies use the same one, so the command shown is exactly what was done.
pub const SERVER_SIDE_MANAGER: &str = "kubectl";

/// Cluster changes described once, like [`KubeOp`]. [`KubeWrite::kubectl_args`] is the
/// command the confirmation shows and the history records, and what runs when the change
/// goes through kubectl; a native API path must do what that command would.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KubeWrite {
    /// `apply --server-side -f -` with the manifest on stdin; with `dry_run`, the server
    /// validates and answers without saving anything (`--dry-run=server`).
    Apply {
        target: Target,
        manifest: String,
        dry_run: bool,
    },
    /// `diff --server-side -f -`: the live objects against what applying would make them.
    Diff { target: Target, manifest: String },
    /// `delete --wait=false <resource>/<name>`.
    Delete {
        target: Target,
        resource: String,
        name: String,
    },
}

impl KubeWrite {
    /// The kubectl arguments for this change.
    pub fn kubectl_args(&self) -> Vec<String> {
        let t = self.target();
        let mut a = kube_args(&t.context, &t.config, &t.namespace);
        match self {
            Self::Apply { dry_run, .. } => {
                a.extend(["apply", "--server-side", "-f", "-"].map(String::from));
                if *dry_run {
                    a.push("--dry-run=server".into());
                }
            }
            Self::Diff { .. } => {
                a.extend(["diff", "--server-side", "-f", "-"].map(String::from));
            }
            Self::Delete { resource, name, .. } => {
                a.extend([
                    "delete".into(),
                    "--wait=false".into(),
                    format!("{resource}/{name}"),
                ]);
            }
        }
        a
    }
    pub fn target(&self) -> &Target {
        match self {
            Self::Apply { target, .. }
            | Self::Diff { target, .. }
            | Self::Delete { target, .. } => target,
        }
    }
    /// The manifest sent on stdin, if the command reads one.
    pub fn manifest(&self) -> Option<&str> {
        match self {
            Self::Apply { manifest, .. } | Self::Diff { manifest, .. } => Some(manifest),
            Self::Delete { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::ALL_CONTAINERS;

    fn target(config: &str, namespace: &str) -> Target {
        Target {
            config: config.into(),
            context: "prod".into(),
            namespace: namespace.into(),
        }
    }
    /// The command line as the history shows it; pinned literally so it cannot drift.
    fn line(op: KubeOp) -> String {
        op.kubectl_args().join(" ")
    }

    #[test]
    fn list_commands_are_unchanged() {
        let list = |config: &str, namespace: &str, resource| {
            line(KubeOp::List {
                target: target(config, namespace),
                selector: None,
                resource,
            })
        };
        assert_eq!(
            list("", ALL_NAMESPACES, "pods"),
            "--context prod --request-timeout=15s get pods -o json --all-namespaces"
        );
        assert_eq!(
            list("/k/config", "web", "deployments"),
            "--kubeconfig /k/config --context prod -n web --request-timeout=15s get deployments -o json"
        );
        // Cluster-scoped resources never get --all-namespaces.
        assert_eq!(
            list("", ALL_NAMESPACES, "nodes"),
            "--context prod --request-timeout=15s get nodes -o json"
        );
        assert_eq!(
            list("", "web", "namespaces"),
            "--context prod -n web --request-timeout=15s get namespaces -o json"
        );
    }
    #[test]
    fn get_top_and_logs_commands_are_unchanged() {
        assert_eq!(
            line(KubeOp::Get {
                target: target("", "web"),
                resource: "pods",
                name: "api-1".into(),
            }),
            "--context prod -n web get pods/api-1 -o yaml --request-timeout=15s"
        );
        assert_eq!(
            line(KubeOp::Top {
                target: target("", ALL_NAMESPACES),
                nodes: true,
            }),
            "--context prod --request-timeout=15s top nodes --no-headers"
        );
        assert_eq!(
            line(KubeOp::Top {
                target: target("", ALL_NAMESPACES),
                nodes: false,
            }),
            "--context prod --request-timeout=15s top pods --no-headers -A"
        );
        assert_eq!(
            line(KubeOp::Top {
                target: target("", "web"),
                nodes: false,
            }),
            "--context prod -n web --request-timeout=15s top pods --no-headers"
        );
        assert_eq!(
            line(KubeOp::Logs {
                target: target("", "web"),
                pod: "api-1".into(),
                container: "app".into(),
                previous: true,
                follow: false,
            }),
            "--context prod -n web logs api-1 --tail=500 -c app --previous"
        );
        assert_eq!(
            line(KubeOp::Logs {
                target: target("", "web"),
                pod: "api-1".into(),
                container: ALL_CONTAINERS.into(),
                previous: false,
                follow: true,
            }),
            "--context prod -n web logs api-1 --tail=500 --all-containers=true --prefix --follow"
        );
    }

    #[test]
    fn write_commands_are_pinned() {
        let apply = |namespace: &str, dry_run| {
            line_w(KubeWrite::Apply {
                target: target("", namespace),
                manifest: "kind: Pod".into(),
                dry_run,
            })
        };
        assert_eq!(apply("", false), "--context prod apply --server-side -f -");
        assert_eq!(
            apply("web", true),
            "--context prod -n web apply --server-side -f - --dry-run=server"
        );
        assert_eq!(
            line_w(KubeWrite::Diff {
                target: target("/k", "web"),
                manifest: String::new(),
            }),
            "--kubeconfig /k --context prod -n web diff --server-side -f -"
        );
        // Delete is the command the app has always confirmed.
        assert_eq!(
            line_w(KubeWrite::Delete {
                target: target("", "web"),
                resource: "deployments".into(),
                name: "api".into(),
            }),
            "--context prod -n web delete --wait=false deployments/api"
        );
    }
    fn line_w(op: KubeWrite) -> String {
        op.kubectl_args().join(" ")
    }
}
